//! kureha#254: only the mark `bot::mail` puts after a file name, 16 hex digits, makes a stored
//! reference a second holder of that name. A file whose own name goes on after a `#` is not one.
//! A marked mail left alone under a name is still listed for it, not said to be missing.

use jiff::Timestamp;
use kureha::bot::forget::{self, Refused};
use kureha::store;

#[test]
fn a_marked_mail_left_alone_is_listed_for_its_name() {
    let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("forget-ref-alone");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let db = dir.join("kureha.db");
    let mut c = store::open(&db).unwrap();
    let marked = "1.host#0123456789abcdef";
    for reference in ["1.host", marked] {
        c.execute(
            "INSERT INTO source_observation (source, source_ref, version, body, observed_at)
             VALUES ('mail', ?1, ?1, 'body', '2026-12-20T09:00:00Z')",
            [reference],
        )
        .unwrap();
    }
    let now: Timestamp = "2026-12-21T08:00:00Z".parse().unwrap();
    forget::forget_exact(&mut c, 1, "mail", "1.host", now).unwrap();

    let refused = forget::forget(&mut c, 1, "mail", "1.host", now).unwrap_err();

    let said = forget::refused_words(&refused);
    assert!(
        said.contains(&format!("kureha forget --source mail --ref '{marked}'\n")),
        "{said}"
    );
    assert!(said.contains("まだ何も削除していません"), "{said}");
    // The command ends in failure, and the mail is still there.
    assert!(forget::run(&db, "mail", "1.host", false).is_err());
    forget::forget(&mut c, 1, "mail", marked, now).unwrap();
    // With no mail of the name at all, it is not found.
    let refused = forget::forget(&mut c, 1, "mail", "1.host", now).unwrap_err();
    assert!(matches!(refused, Refused::NotFound), "{refused:?}");
}

#[test]
fn a_file_name_that_only_looks_marked_is_another_file() {
    let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("forget-ref-mark");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut c = store::open(&dir.join("kureha.db")).unwrap();
    // 16 characters after the `#`, not all of them hex digits.
    for reference in ["1.host", "1.host#0123456789abcdeg"] {
        c.execute(
            "INSERT INTO source_observation (source, source_ref, version, body, observed_at)
             VALUES ('mail', ?1, ?1, 'body', '2026-12-20T09:00:00Z')",
            [reference],
        )
        .unwrap();
    }
    let now: Timestamp = "2026-12-21T08:00:00Z".parse().unwrap();

    let told = forget::forget(&mut c, 1, "mail", "1.host", now).unwrap();

    assert_eq!(told.rows, 1);
    let left: String = c
        .query_row("SELECT source_ref FROM source_observation", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(left, "1.host#0123456789abcdeg");
}
