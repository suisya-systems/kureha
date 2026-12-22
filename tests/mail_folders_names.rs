//! kureha#231, from the diff review: two folders can use one file name. A copy of a message under
//! the same name does not replace the copy read first, and two messages of which one or both give
//! no `Message-ID` do not hide each other.

use jiff::Timestamp;
use kureha::bot::mail;
use kureha::store;
use rusqlite::Connection;
use std::fs;
use std::path::{Path, PathBuf};

fn at(s: &str) -> Timestamp {
    s.parse().unwrap()
}

/// Two empty Maildirs and a record.
fn world(name: &str) -> (PathBuf, PathBuf, Connection) {
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("mail-names-{name}"));
    let _ = fs::remove_dir_all(&root);
    let (a, b) = (root.join("a"), root.join("b"));
    fs::create_dir_all(a.join("cur")).unwrap();
    fs::create_dir_all(b.join("cur")).unwrap();
    let conn = store::open(&root.join("kureha.db")).unwrap();
    (a, b, conn)
}

fn put(dir: &Path, text: &str) {
    fs::write(dir.join("cur/1.host:2,S"), text).unwrap();
}

/// One read of `dirs`; the folders that could not be read.
fn read(c: &Connection, dirs: &[&PathBuf]) -> usize {
    let dirs: Vec<PathBuf> = dirs.iter().map(|d| d.to_path_buf()).collect();
    let out = mail::read_all(c, 1, &dirs, at("2026-12-20T09:00:00Z")).unwrap();
    out.iter().filter(|f| f.result.is_err()).count()
}

/// The body of the latest version of each message, as its readers take it, in order of its text.
fn latest(c: &Connection) -> Vec<String> {
    c.prepare(
        "SELECT body FROM source_observation s
         WHERE id = (SELECT max(id) FROM source_observation o WHERE o.source_ref = s.source_ref)
         ORDER BY body",
    )
    .unwrap()
    .query_map([], |r| r.get(0))
    .unwrap()
    .map(Result::unwrap)
    .collect()
}

fn rows(c: &Connection) -> i64 {
    c.query_row("SELECT count(*) FROM source_observation", [], |r| r.get(0))
        .unwrap()
}

const MINE: &str = "From: me@example.com\nMessage-ID: <m@example.com>\n\nyes\n";
const LISTS: &str = "From: list@example.com\nMessage-ID: <m@example.com>\n\nyes\n";

#[test]
fn a_copy_under_the_same_file_name_does_not_replace_the_first() {
    let (sent, inbox, c) = world("copy");
    put(&sent, MINE);
    put(&inbox, LISTS);
    assert_eq!(read(&c, &[&sent, &inbox]), 0);
    assert_eq!(read(&c, &[&sent, &inbox]), 0);
    assert_eq!(latest(&c), [MINE]);
    assert_eq!(rows(&c), 1);

    // Nor while the first one's folder cannot be read.
    fs::rename(&sent, sent.with_extension("away")).unwrap();
    assert_eq!(read(&c, &[&sent, &inbox]), 1);
    assert_eq!(rows(&c), 1);
}

#[test]
fn a_copy_does_not_replace_a_message_read_while_one_folder_was_set() {
    let (inbox, sent, c) = world("upgrade");
    put(&inbox, MINE);
    assert_eq!(read(&c, &[&inbox]), 0);
    put(&sent, LISTS);
    assert_eq!(read(&c, &[&sent, &inbox]), 0);
    assert_eq!(read(&c, &[&sent, &inbox]), 0);
    assert_eq!(latest(&c), [MINE]);
    assert_eq!(rows(&c), 1);
}

#[test]
fn messages_with_one_file_name_and_no_message_id_are_both_kept() {
    let with_id = "From: a@example.com\nMessage-ID: <a@example.com>\n\nfirst\n";
    let (no_id, other) = (
        "From: b@example.com\n\nsecond\n",
        "From: c@example.com\n\nthird\n",
    );
    for (name, first, second) in [
        ("second-without", with_id, no_id),
        ("first-without", no_id, with_id),
        ("both-without", no_id, other),
    ] {
        let (a, b, c) = world(name);
        put(&a, first);
        put(&b, second);
        assert_eq!(read(&c, &[&a, &b]), 0);
        assert_eq!(read(&c, &[&a, &b]), 0);
        let mut want = [first, second];
        want.sort();
        assert_eq!(latest(&c), want, "{name}");
        assert_eq!(rows(&c), 2, "{name}");
    }
}

#[test]
fn a_copy_of_a_message_told_apart_by_its_id_does_not_replace_it() {
    let (a, b, c) = world("three");
    let third = b.with_extension("third");
    fs::create_dir_all(third.join("cur")).unwrap();
    let other = "From: a@example.com\nMessage-ID: <x@example.com>\n\nfirst\n";
    put(&a, other);
    put(&b, MINE);
    put(&third, LISTS);
    assert_eq!(read(&c, &[&a, &b, &third]), 0);
    assert_eq!(read(&c, &[&a, &b, &third]), 0);
    assert_eq!(latest(&c), [other, MINE]);
    assert_eq!(rows(&c), 2);
}

#[test]
fn a_message_changed_just_before_a_second_folder_is_set_is_a_new_version() {
    let (a, b, c) = world("changed-upgrade");
    // The one folder was elsewhere before: where a row was read from follows the setting.
    let old = a.with_extension("old");
    fs::create_dir_all(old.join("cur")).unwrap();
    put(&old, MINE);
    assert_eq!(read(&c, &[&old]), 0);
    put(&a, MINE);
    assert_eq!(read(&c, &[&a]), 0);
    let changed = MINE.replace("yes", "no");
    put(&a, &changed);
    assert_eq!(read(&c, &[&a, &b]), 0);
    assert_eq!(latest(&c), [changed]);
    assert_eq!(rows(&c), 2);
}

#[test]
fn a_message_moved_and_then_changed_is_a_new_version_of_itself() {
    let no_id = "From: b@example.com\n\nyes\n";
    for (name, text) in [("moved-id", MINE), ("moved-no-id", no_id)] {
        // With another message under the file name in a third folder, read first, and without.
        for other in [None, Some("From: c@example.com\n\nother\n")] {
            let (a, b, c) = world(name);
            let first = a.with_extension("first");
            fs::create_dir_all(first.join("cur")).unwrap();
            if let Some(other) = other {
                put(&first, other);
            }
            put(&a, text);
            assert_eq!(read(&c, &[&first, &a, &b]), 0);
            fs::rename(a.join("cur/1.host:2,S"), b.join("cur/1.host:2,S")).unwrap();
            assert_eq!(read(&c, &[&first, &a, &b]), 0);
            let changed = text.replace("yes", "no");
            put(&b, &changed);
            assert_eq!(read(&c, &[&first, &a, &b]), 0);
            let mut want: Vec<&str> = other.into_iter().chain([changed.as_str()]).collect();
            want.sort();
            assert_eq!(latest(&c), want, "{name}");
            assert_eq!(rows(&c), want.len() as i64 + 1, "{name}");
        }
    }
}

#[test]
fn a_copy_does_not_take_over_when_the_first_one_is_deleted() {
    let (sent, inbox, c) = world("first-deleted");
    put(&sent, MINE);
    put(&inbox, LISTS);
    assert_eq!(read(&c, &[&sent, &inbox]), 0);
    fs::remove_file(sent.join("cur/1.host:2,S")).unwrap();
    assert_eq!(read(&c, &[&sent, &inbox]), 0);
    assert_eq!(read(&c, &[&sent, &inbox]), 0);
    assert_eq!(latest(&c), [MINE]);
    assert_eq!(rows(&c), 1);
}

#[test]
fn a_changed_message_is_still_a_new_version_and_a_moved_one_no_new_row() {
    let (a, b, c) = world("changed");
    put(&a, "From: a@example.com\n\nfirst\n");
    assert_eq!(read(&c, &[&a, &b]), 0);
    let changed = "From: a@example.com\n\nchanged\n";
    put(&a, changed);
    assert_eq!(read(&c, &[&a, &b]), 0);
    assert_eq!(latest(&c), [changed]);
    assert_eq!(rows(&c), 2);

    fs::rename(a.join("cur/1.host:2,S"), b.join("cur/1.host:2,S")).unwrap();
    assert_eq!(read(&c, &[&a, &b]), 0);
    assert_eq!(rows(&c), 2);
}
