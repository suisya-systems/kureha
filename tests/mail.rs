//! kureha#93: a connector reads a Maildir folder into `source_observation` rows (source `mail`,
//! `source_ref` the file's stable name without its flags, `version` a hash of its content), and
//! records "last read at". It only reads: it never writes to the folder.

use jiff::Timestamp;
use kureha::bot::{connector, mail};
use kureha::store;
use rusqlite::Connection;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

fn dir(name: &str) -> PathBuf {
    let d = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("mail-{name}"));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(d.join("new")).unwrap();
    fs::create_dir_all(d.join("cur")).unwrap();
    d
}

fn conn(folder: &Path) -> Connection {
    store::open(&folder.join("kureha.db")).unwrap()
}

fn at(s: &str) -> Timestamp {
    s.parse().unwrap()
}

fn rows(c: &Connection) -> Vec<(String, String, String)> {
    let mut stmt = c
        .prepare("SELECT source, source_ref, body FROM source_observation ORDER BY id")
        .unwrap();
    stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

#[test]
fn same_message_read_twice_is_one_row() {
    let d = dir("twice");
    fs::write(d.join("new/1700000000.M1P2.host"), "Subject: hi\n\nhello\n").unwrap();
    let c = conn(&d);

    let first = mail::read(&c, 1, &d, at("2026-12-20T09:00:00Z")).unwrap();
    let second = mail::read(&c, 1, &d, at("2026-12-20T09:05:00Z")).unwrap();

    assert_eq!(first.new, 1);
    assert_eq!(second.new, 0);
    assert_eq!(
        rows(&c),
        vec![(
            "mail".to_string(),
            "1700000000.M1P2.host".to_string(),
            "Subject: hi\n\nhello\n".to_string()
        )]
    );
}

#[test]
fn flags_and_moving_to_cur_do_not_make_a_new_row() {
    let d = dir("flags");
    fs::write(d.join("new/m1.host"), "body").unwrap();
    let c = conn(&d);
    mail::read(&c, 1, &d, at("2026-12-20T09:00:00Z")).unwrap();

    fs::rename(d.join("new/m1.host"), d.join("cur/m1.host:2,S")).unwrap();
    mail::read(&c, 1, &d, at("2026-12-20T09:05:00Z")).unwrap();

    let refs: Vec<String> = rows(&c).into_iter().map(|r| r.1).collect();
    assert_eq!(refs, vec!["m1.host".to_string()]);
}

#[test]
fn a_changed_message_is_a_new_version() {
    let d = dir("changed");
    fs::write(d.join("cur/m1.host:2,S"), "first").unwrap();
    let c = conn(&d);
    mail::read(&c, 1, &d, at("2026-12-20T09:00:00Z")).unwrap();
    fs::write(d.join("cur/m1.host:2,S"), "second").unwrap();
    let r = mail::read(&c, 1, &d, at("2026-12-20T09:05:00Z")).unwrap();

    assert_eq!(r.new, 1);
    let got = rows(&c);
    assert_eq!(got.len(), 2);
    assert_eq!(got[0].2, "first");
    assert_eq!(got[1].2, "second");
    let versions: i64 = c
        .query_row(
            "SELECT COUNT(DISTINCT version) FROM source_observation",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(versions, 2);
}

#[test]
fn a_message_in_deleted_is_not_read_in_again() {
    let d = dir("deleted");
    fs::write(d.join("new/m1.host"), "secret").unwrap();
    let c = conn(&d);
    mail::read(&c, 1, &d, at("2026-12-20T09:00:00Z")).unwrap();
    let (id, version): (i64, String) = c
        .query_row("SELECT id, version FROM source_observation", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    // What forget does: a `deleted` row, then the row itself goes.
    c.execute(
        "INSERT INTO deleted (account, at, source_table, source_id, source, source_ref, version)
         VALUES (1, '2026-12-20T09:01:00Z', 'source_observation', ?1, 'mail', 'm1.host', ?2)",
        rusqlite::params![id, version],
    )
    .unwrap();
    c.execute("DELETE FROM source_observation", []).unwrap();

    let r = mail::read(&c, 1, &d, at("2026-12-20T09:05:00Z")).unwrap();

    assert_eq!(r.new, 0);
    assert!(rows(&c).is_empty());
}

#[test]
fn last_read_at_is_recorded() {
    let d = dir("lastread");
    let c = conn(&d);
    mail::read(&c, 1, &d, at("2026-12-20T09:00:00Z")).unwrap();
    let got = connector::read_back(&c, 1, mail::CONNECTOR)
        .unwrap()
        .unwrap();
    assert_eq!(got.last_read_at, Some(at("2026-12-20T09:00:00Z")));
}

#[test]
fn the_folder_is_only_read() {
    let d = dir("readonly");
    fs::write(d.join("new/m1.host"), "body").unwrap();
    fs::write(d.join("cur/m2.host:2,S"), "body2").unwrap();
    let c = conn(&d);
    let snapshot = |d: &Path| {
        let mut v = Vec::new();
        for sub in ["new", "cur", "tmp"] {
            if let Ok(es) = fs::read_dir(d.join(sub)) {
                for e in es {
                    let e = e.unwrap();
                    v.push((e.path(), fs::read(e.path()).unwrap()));
                }
            }
        }
        v.sort();
        v
    };
    let before = snapshot(&d);
    // Neither the folder nor a message may be written: take the permission away.
    for sub in ["new", "cur"] {
        for e in fs::read_dir(d.join(sub)).unwrap() {
            fs::set_permissions(e.unwrap().path(), fs::Permissions::from_mode(0o444)).unwrap();
        }
        fs::set_permissions(d.join(sub), fs::Permissions::from_mode(0o555)).unwrap();
    }

    let r = mail::read(&c, 1, &d, at("2026-12-20T09:00:00Z"));

    for sub in ["new", "cur"] {
        fs::set_permissions(d.join(sub), fs::Permissions::from_mode(0o755)).unwrap();
    }
    assert_eq!(r.unwrap().new, 2);
    assert_eq!(snapshot(&d), before);
    assert!(!d.join("tmp").exists());
}

#[test]
fn a_missing_or_unreadable_folder_names_the_setting() {
    let d = dir("missing");
    let c = conn(&d);
    let err = mail::read(&c, 1, &d.join("nowhere"), at("2026-12-20T09:00:00Z")).unwrap_err();
    assert!(err.to_string().contains(mail::SETTING), "{err}");
    // A folder that is no Maildir (no `cur` nor `new`) is told the same way.
    let plain = d.join("plain");
    fs::create_dir_all(&plain).unwrap();
    let err = mail::read(&c, 1, &plain, at("2026-12-20T09:00:00Z")).unwrap_err();
    assert!(err.to_string().contains(mail::SETTING), "{err}");
    // A failed read is not a read: no "last read at".
    assert!(
        connector::read_back(&c, 1, mail::CONNECTOR)
            .unwrap()
            .is_none()
    );
}
