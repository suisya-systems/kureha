//! kureha#93: a read that fails on one message writes nothing: no rows of the messages before it,
//! and no "last read at".

use jiff::Timestamp;
use kureha::bot::{connector, mail};
use kureha::store;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

#[test]
fn a_failed_read_leaves_no_rows_and_no_last_read() {
    let d = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("mail-rollback");
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(d.join("cur")).unwrap();
    fs::write(d.join("cur/a.host"), "good").unwrap();
    fs::write(d.join("cur/b.host"), "locked").unwrap();
    fs::set_permissions(d.join("cur/b.host"), fs::Permissions::from_mode(0o000)).unwrap();
    // A process allowed to read anything (root) cannot show the failure.
    if fs::read(d.join("cur/b.host")).is_ok() {
        return;
    }
    let c = store::open(&d.join("kureha.db")).unwrap();
    let now: Timestamp = "2026-12-20T09:00:00Z".parse().unwrap();

    let err = mail::read(&c, 1, &d, now).unwrap_err();

    assert!(err.to_string().contains(mail::SETTING), "{err}");
    let rows: i64 = c
        .query_row("SELECT COUNT(*) FROM source_observation", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rows, 0);
    assert!(
        connector::read_back(&c, 1, mail::CONNECTOR)
            .unwrap()
            .is_none()
    );
}
