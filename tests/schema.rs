//! kureha#86: every table carries the account its rows belong to, and one migration holds the
//! tables the later phases need (matters, drafts, approvals, sends, track record, methods,
//! "about you", connector read positions, handovers, money caps and spend, absences and the
//! "deleted" rows of forget). An older database is copied first, and its rows get the one
//! account there is.

use jiff::Timestamp;
use kureha::store::{self, Who};
use rusqlite::Connection;
use std::path::{Path, PathBuf};

const V1: &str = include_str!("fixtures/screen_model_v1.json");

/// The tables the migration adds, `account` first: it names the accounts.
const NEW_TABLES: &[&str] = &[
    "account",
    "matter",
    "draft",
    "approval",
    "send",
    "kind_stage",
    "track_record",
    "absence",
    "method",
    "about_you",
    "connector_read",
    "handover",
    "money_cap",
    "spend",
    "deleted",
];

/// The schema version before the migration that adds the account column.
const BEFORE_ACCOUNTS: i64 = 10;

fn fresh_db(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("schema-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("kureha.db")
}

/// The tables of the database, SQLite's own (`sqlite_%`) left out.
fn tables(conn: &Connection) -> Vec<String> {
    let mut stmt = conn
        .prepare(
            "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite\\_%' \
             ESCAPE '\\' ORDER BY name",
        )
        .unwrap();
    stmt.query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

/// The `account` column of `table`, if it has one: whether it is NOT NULL.
fn account_not_null(conn: &Connection, table: &str) -> Option<bool> {
    conn.query_row(
        "SELECT \"notnull\" FROM pragma_table_info(?1) WHERE name = 'account'",
        [table],
        |r| r.get::<_, i64>(0),
    )
    .ok()
    .map(|n| n == 1)
}

fn count(conn: &Connection, table: &str) -> i64 {
    conn.query_row(&format!("SELECT count(*) FROM \"{table}\""), [], |r| {
        r.get(0)
    })
    .unwrap()
}

fn before_copy(path: &Path) -> PathBuf {
    PathBuf::from(format!(
        "{}.before-v{}",
        path.display(),
        store::SCHEMA_VERSION
    ))
}

#[test]
fn every_table_has_an_account_column() {
    let path = fresh_db("every");
    let conn = store::open(&path).unwrap();
    let all = tables(&conn);

    for table in NEW_TABLES {
        assert!(all.iter().any(|t| t == table), "no table {table}: {all:?}");
    }
    for table in &all {
        assert_eq!(
            account_not_null(&conn, table),
            Some(true),
            "table {table} has no NOT NULL account column"
        );
    }

    // Nothing writes the new tables yet; the one account there is is account 1.
    for table in &NEW_TABLES[1..] {
        assert_eq!(count(&conn, table), 0, "table {table} has rows");
    }
    let accounts: Vec<i64> = conn
        .prepare("SELECT account FROM account")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(accounts, vec![1]);
}

#[test]
fn existing_rows_get_the_one_account_after_a_backup() {
    let path = fresh_db("existing");
    let _ = std::fs::remove_file(before_copy(&path));
    {
        let mut conn = store::open(&path).unwrap();
        let at: Timestamp = "2026-12-17T09:00:00Z".parse().unwrap();
        assert_eq!(store::import(&mut conn, V1, at).unwrap(), 3);
        store::utterance_add(&conn, at, Who::Person, "hello", false).unwrap();
    }

    // Put the database back to the schema before the account column: no new table, and no
    // account column on the tables that were there.
    let old_tables: Vec<String>;
    let old_counts: Vec<i64>;
    {
        let conn = Connection::open(&path).unwrap();
        for table in NEW_TABLES {
            conn.execute_batch(&format!("DROP TABLE \"{table}\";"))
                .unwrap();
        }
        // kureha#123: the table of the later migration has `account` in its unique key, so the
        // column cannot be dropped from it; put the database back before that migration too.
        conn.execute_batch("DROP TABLE source_observation;")
            .unwrap();
        old_tables = tables(&conn);
        for table in &old_tables {
            conn.execute_batch(&format!("ALTER TABLE \"{table}\" DROP COLUMN account;"))
                .unwrap();
        }
        conn.pragma_update(None, "user_version", BEFORE_ACCOUNTS)
            .unwrap();
        old_counts = old_tables.iter().map(|t| count(&conn, t)).collect();
    }
    assert!(old_counts.iter().sum::<i64>() > 0, "no rows to migrate");

    let conn = store::open(&path).unwrap();

    // The copy taken before the migration still has the old schema.
    let copy = before_copy(&path);
    assert!(copy.exists(), "no copy at {}", copy.display());
    let old = Connection::open(&copy).unwrap();
    for table in &old_tables {
        assert_eq!(account_not_null(&old, table), None, "copy of {table}");
    }

    // Every row that was there is still there, and belongs to account 1.
    for (table, before) in old_tables.iter().zip(&old_counts) {
        assert_eq!(count(&conn, table), *before, "rows of {table}");
        let other: i64 = conn
            .query_row(
                &format!("SELECT count(*) FROM \"{table}\" WHERE account IS NOT 1"),
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(other, 0, "rows of {table} outside account 1");
    }
    for table in NEW_TABLES {
        assert_eq!(account_not_null(&conn, table), Some(true), "{table}");
    }
}
