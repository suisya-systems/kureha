//! kureha#123: the id of a `source_observation` row is never used again once the row is deleted,
//! because forget keeps the `handover` and `deleted` rows that name it by that id.

use kureha::store;

#[test]
fn a_deleted_source_row_id_is_not_given_to_a_later_message() {
    let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("source-observation-ids");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let conn = store::open(&dir.join("kureha.db")).unwrap();

    let insert = |source_ref: &str| -> i64 {
        conn.execute(
            "INSERT INTO source_observation (source, source_ref, version, body, observed_at)
             VALUES ('mail', ?1, 'v1', 'hello', '2026-12-20T09:00:00Z')",
            [source_ref],
        )
        .unwrap();
        conn.last_insert_rowid()
    };

    let first = insert("msg-1");
    conn.execute(
        "INSERT INTO handover (account, at, provider, source_table, source_id)
         VALUES (1, '2026-12-20T09:05:00Z', 'provider-a', 'source_observation', ?1)",
        [first],
    )
    .unwrap();
    // Forget deletes the row; the handover row stays.
    conn.execute("DELETE FROM source_observation WHERE id = ?1", [first])
        .unwrap();

    let second = insert("msg-2");
    assert_ne!(
        second, first,
        "the id of a deleted row was given to another message"
    );
    let handed: i64 = conn
        .query_row(
            "SELECT count(*) FROM handover h JOIN source_observation s
             ON h.source_table = 'source_observation' AND h.source_id = s.id",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        handed, 0,
        "a retained handover row now names an unrelated message"
    );
}
