//! kureha#254: two mail folders can hold different mails under one file name, stored as `<name>`
//! and `<name>#<16 hex>`. `kureha forget` with the bare name then deletes nothing and names both,
//! so that the person takes the one they mean.

use jiff::Timestamp;
use kureha::bot::mail;
use kureha::store;
use rusqlite::Connection;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Two Maildirs, each with a file named `1.host`, read into a record.
fn world(name: &str, first: &str, second: &str) -> (PathBuf, PathBuf, PathBuf) {
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("forget-ref-{name}"));
    let _ = fs::remove_dir_all(&root);
    let (a, b) = (root.join("a"), root.join("b"));
    for (dir, text) in [(&a, first), (&b, second)] {
        fs::create_dir_all(dir.join("cur")).unwrap();
        fs::write(dir.join("cur/1.host:2,S"), text).unwrap();
    }
    let db = root.join("kureha.db");
    let conn = store::open(&db).unwrap();
    let now: Timestamp = "2026-12-20T09:00:00Z".parse().unwrap();
    let read = mail::read_all(&conn, 1, &[a.clone(), b.clone()], now).unwrap();
    assert!(read.iter().all(|f| f.result.is_ok()));
    (db, a, b)
}

/// The built `kureha forget --source mail --ref <reference> <more>`: whether it succeeded, and
/// what it printed.
fn forget(db: &Path, reference: &str, more: &[&str]) -> (bool, String) {
    // A test fixture: it runs the built kureha binary, not product code (kureha#63).
    #[allow(clippy::disallowed_methods)]
    let out = Command::new(env!("CARGO_BIN_EXE_kureha"))
        .args(["forget", "--source", "mail", "--ref", reference])
        .args(more)
        .env_clear()
        .env("KUREHA_DB", db)
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stdout) + String::from_utf8_lossy(&out.stderr);
    (out.status.success(), said.into_owned())
}

/// The stored references, in order.
fn refs(db: &Path) -> Vec<String> {
    let c = Connection::open(db).unwrap();
    c.prepare("SELECT source_ref FROM source_observation ORDER BY source_ref")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

const ONE: &str = "Message-ID: <one@example.com>\nDate: Tue, 1 Dec 2026 10:00:00 +0000\n\nfirst\n";
const TWO: &str = "Message-ID: <two@example.com>\nDate: Wed, 2 Dec 2026 11:00:00 +0000\n\nsecond\n";

#[test]
fn a_file_name_held_by_two_mails_is_not_forgotten_blind() {
    let (db, a, b) = world("blind", ONE, TWO);
    let held = refs(&db);
    assert_eq!(held.len(), 2);
    assert_eq!(held[0], "1.host");
    assert!(held[1].starts_with("1.host#"), "{held:?}");

    let (succeeded, said) = forget(&db, "1.host", &[]);
    assert_eq!(refs(&db), held, "something was deleted: {said}");
    assert!(!succeeded, "{said}");
    // Each stored reference on a line of its own with its folder and date.
    for (reference, folder, date) in [
        (&held[0], &a, "2026-12-01T10:00:00Z"),
        (&held[1], &b, "2026-12-02T11:00:00Z"),
    ] {
        let line = said
            .lines()
            .find(|l| l.contains(&format!("「{reference}」")))
            .unwrap_or_else(|| panic!("{reference} is not named: {said}"));
        assert!(line.contains(folder.to_str().unwrap()), "{line}");
        assert!(line.contains(date), "{line}");
    }
    assert!(
        !said.contains("first") && !said.contains("second"),
        "{said}"
    );
}

#[test]
fn the_named_one_of_the_two_is_forgotten() {
    // The marked reference names one mail.
    let (db, _, _) = world("marked", ONE, TWO);
    let held = refs(&db);
    let (succeeded, said) = forget(&db, &held[1], &[]);
    assert!(succeeded, "{said}");
    assert_eq!(refs(&db), ["1.host"]);

    // The one stored under the bare name is taken with `--exact`.
    let (db, _, _) = world("exact", ONE, TWO);
    let held = refs(&db);
    let (succeeded, said) = forget(&db, "1.host", &["--exact"]);
    assert!(succeeded, "{said}");
    assert_eq!(refs(&db), held[1..]);
}

#[test]
fn a_file_name_held_by_one_mail_is_forgotten_as_before() {
    // The same `Message-ID`: one message, stored once.
    let (db, _, _) = world("single", ONE, ONE);
    assert_eq!(refs(&db), ["1.host"]);
    let (succeeded, said) = forget(&db, "1.host", &[]);
    assert!(succeeded, "{said}");
    assert!(refs(&db).is_empty(), "{said}");
}
