//! kureha#123: an observation from a source other than makiba (a mail first) lives in one shared
//! table, `source_observation`, with a text source id, a version and a body. `matter` can name
//! one of its rows, and `deleted` can say which source row forget removed. The tables of makiba's
//! own entries (`observation`, `present`) are not touched.

use jiff::Timestamp;
use kureha::store;
use rusqlite::Connection;
use std::path::{Path, PathBuf};

const V1: &str = include_str!("fixtures/screen_model_v1.json");

/// The schema version before the migration that adds `source_observation`.
const BEFORE_SOURCES: i64 = 11;

fn fresh_db(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("source-observation-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("kureha.db")
}

fn columns(conn: &Connection, table: &str) -> Vec<(String, bool)> {
    let mut stmt = conn
        .prepare("SELECT name, \"notnull\" FROM pragma_table_info(?1) ORDER BY cid")
        .unwrap();
    stmt.query_map([table], |r| Ok((r.get(0)?, r.get::<_, i64>(1)? == 1)))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

fn has_column(conn: &Connection, table: &str, column: &str) -> bool {
    columns(conn, table).iter().any(|(c, _)| c == column)
}

fn insert_source(conn: &Connection, source_ref: &str, version: &str) -> rusqlite::Result<usize> {
    conn.execute(
        "INSERT INTO source_observation (source, source_ref, version, body, observed_at)
         VALUES ('mail', ?1, ?2, 'hello', '2026-12-20T09:00:00Z')",
        [source_ref, version],
    )
}

fn insert_matter(
    conn: &Connection,
    observation_id: Option<i64>,
    source_observation_id: Option<i64>,
) -> rusqlite::Result<usize> {
    conn.execute(
        "INSERT INTO matter (account, kind, summary, observation_id, source_observation_id,
                             state, written_by, created_at)
         VALUES (1, 'reply', 'needs a reply', ?1, ?2, 'open', 'ai', '2026-12-20T09:00:00Z')",
        rusqlite::params![observation_id, source_observation_id],
    )
}

#[test]
fn a_mail_row_is_unique_per_message_and_version() {
    let path = fresh_db("unique");
    let conn = store::open(&path).unwrap();

    // The account column is NOT NULL, and the body and the text id are kept as given.
    let cols = columns(&conn, "source_observation");
    for name in [
        "account",
        "source",
        "source_ref",
        "version",
        "body",
        "detail",
        "observed_at",
    ] {
        assert_eq!(
            cols.iter().find(|(c, _)| c == name).map(|(_, nn)| *nn),
            Some(true),
            "column {name} of source_observation: {cols:?}"
        );
    }
    assert!(has_column(&conn, "source_observation", "body_expired_at"));

    assert_eq!(insert_source(&conn, "msg-1", "v1").unwrap(), 1);
    // The same message at the same version is refused: reading it again makes no second row.
    assert!(insert_source(&conn, "msg-1", "v1").is_err());
    // A changed message is a new version; another message is another row.
    assert_eq!(insert_source(&conn, "msg-1", "v2").unwrap(), 1);
    assert_eq!(insert_source(&conn, "msg-2", "v1").unwrap(), 1);

    // The account is account 1 unless a writer says otherwise, and `detail` is JSON.
    let account: i64 = conn
        .query_row("SELECT DISTINCT account FROM source_observation", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(account, 1);
    assert!(
        conn.execute(
            "INSERT INTO source_observation (source, source_ref, version, body, detail, observed_at)
             VALUES ('mail', 'msg-3', 'v1', '', 'not json', '2026-12-20T09:00:00Z')",
            [],
        )
        .is_err()
    );
}

#[test]
fn a_matter_names_a_makiba_entry_or_a_source_row_never_both() {
    let path = fresh_db("matter");
    let mut conn = store::open(&path).unwrap();
    let at: Timestamp = "2026-12-20T09:00:00Z".parse().unwrap();
    store::import(&mut conn, V1, at).unwrap();
    insert_source(&conn, "msg-1", "v1").unwrap();

    let observation: i64 = conn
        .query_row("SELECT MIN(id) FROM observation", [], |r| r.get(0))
        .unwrap();
    let source_row: i64 = conn
        .query_row("SELECT id FROM source_observation", [], |r| r.get(0))
        .unwrap();

    assert_eq!(insert_matter(&conn, Some(observation), None).unwrap(), 1);
    assert_eq!(insert_matter(&conn, None, Some(source_row)).unwrap(), 1);
    assert_eq!(insert_matter(&conn, None, None).unwrap(), 1);
    assert!(insert_matter(&conn, Some(observation), Some(source_row)).is_err());
}

#[test]
fn a_deleted_row_says_which_source_row_it_was() {
    let path = fresh_db("deleted");
    let conn = store::open(&path).unwrap();
    for column in ["source", "source_ref", "version"] {
        assert!(has_column(&conn, "deleted", column), "deleted.{column}");
    }
    // A deleted makiba or utterance row names no source; a source row names all three.
    conn.execute(
        "INSERT INTO deleted (account, at, source_table, source_id)
         VALUES (1, '2026-12-20T09:00:00Z', 'utterance', 5)",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO deleted (account, at, source_table, source_id, source, source_ref, version)
         VALUES (1, '2026-12-20T09:00:00Z', 'source_observation', 9, 'mail', 'msg-1', 'v1')",
        [],
    )
    .unwrap();
}

fn before_copy(path: &Path) -> PathBuf {
    PathBuf::from(format!(
        "{}.before-v{}",
        path.display(),
        store::SCHEMA_VERSION
    ))
}

#[test]
fn an_older_database_is_copied_then_gets_the_table_with_its_rows_kept() {
    let path = fresh_db("upgrade");
    let _ = std::fs::remove_file(before_copy(&path));
    let makiba_rows: i64;
    {
        let mut conn = store::open(&path).unwrap();
        let at: Timestamp = "2026-12-20T09:00:00Z".parse().unwrap();
        store::import(&mut conn, V1, at).unwrap();
        // Put the database back to the schema before the migration.
        conn.execute_batch(
            "DROP TABLE source_observation;
             ALTER TABLE matter DROP COLUMN source_observation_id;
             ALTER TABLE deleted DROP COLUMN source;
             ALTER TABLE deleted DROP COLUMN source_ref;
             ALTER TABLE deleted DROP COLUMN version;",
        )
        .unwrap();
        conn.pragma_update(None, "user_version", BEFORE_SOURCES)
            .unwrap();
        makiba_rows = conn
            .query_row("SELECT count(*) FROM observation", [], |r| r.get(0))
            .unwrap();
    }
    assert!(makiba_rows > 0);

    let conn = store::open(&path).unwrap();

    // The copy taken first still has the old schema; the opened database has the new one.
    let copy = before_copy(&path);
    assert!(copy.exists(), "no copy at {}", copy.display());
    let old = Connection::open(&copy).unwrap();
    assert!(columns(&old, "source_observation").is_empty());
    assert!(!columns(&conn, "source_observation").is_empty());
    assert!(has_column(&conn, "matter", "source_observation_id"));

    // makiba's rows are where they were.
    let after: i64 = conn
        .query_row("SELECT count(*) FROM observation", [], |r| r.get(0))
        .unwrap();
    assert_eq!(after, makiba_rows);
}
