//! kureha#181: `utterance` and `about_you` ids are reused after a delete, so a forget lists only
//! the handovers written at or after the row it deletes, never those of an earlier row that had
//! the same id.

use jiff::Timestamp;
use kureha::store;

#[test]
fn a_forget_does_not_list_the_handovers_of_an_earlier_row_with_the_same_id() {
    let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("forget-reused-181");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut c = store::open(&dir.join("kureha.db")).unwrap();
    let t = |s: &str| -> Timestamp { s.parse().unwrap() };
    let insert = |c: &rusqlite::Connection, at: &str| {
        c.execute(
            "INSERT INTO utterance (at, who, body, stopped) VALUES (?1, 'person', 'x', 0)",
            [at],
        )
        .unwrap();
    };
    let hand = |c: &rusqlite::Connection, at: &str, provider: &str| {
        c.execute(
            "INSERT INTO handover (account, at, provider, model, source_table, source_id)
             VALUES (1, ?1, ?2, NULL, 'utterance', 1)",
            [at, provider],
        )
        .unwrap();
    };
    insert(&c, "2026-12-01T10:00:00Z");
    hand(&c, "2026-12-01T10:01:00Z", "old-provider");
    let (n, handed) =
        store::forget_before_listing(&mut c, t("2026-12-02T00:00:00Z"), t("2026-12-02T00:00:00Z"))
            .unwrap();
    assert_eq!((n, handed.len()), (1, 1));

    // The id is taken again by a later utterance, handed to another provider.
    insert(&c, "2026-12-03T10:00:00Z");
    hand(&c, "2026-12-03T10:01:00Z", "new-provider");
    let (n, handed) =
        store::forget_before_listing(&mut c, t("2026-12-04T00:00:00Z"), t("2026-12-04T00:00:00Z"))
            .unwrap();
    assert_eq!(n, 1);
    let providers: Vec<&str> = handed.iter().map(|h| h.provider.as_str()).collect();
    assert_eq!(providers, ["new-provider"]);
}

/// Instants are compared as instants: a handover a fraction of a second after its row counts,
/// though its text sorts before the row's.
#[test]
fn a_handover_a_fraction_of_a_second_after_its_row_is_listed() {
    let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("forget-fraction-181");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let c = store::open(&dir.join("kureha.db")).unwrap();
    c.execute(
        "INSERT INTO utterance (at, who, body, stopped) VALUES ('2026-12-01T10:00:00Z', 'person', 'x', 0)",
        [],
    )
    .unwrap();
    c.execute(
        "INSERT INTO about_you (account, body, state, proposed_by, proposed_at)
         VALUES (1, 'x', 'proposed', 'ai', '2026-12-01T10:00:00Z')",
        [],
    )
    .unwrap();
    for table in ["utterance", "about_you"] {
        c.execute(
            "INSERT INTO handover (account, at, provider, model, source_table, source_id)
             VALUES (1, '2026-12-01T10:00:00.5Z', 'p', NULL, ?1, 1)",
            [table],
        )
        .unwrap();
        let handed = kureha::bot::forget::handed_of(&c, 1, table, &[1]).unwrap();
        assert_eq!(handed.len(), 1, "{table}: {handed:?}");
    }
}
