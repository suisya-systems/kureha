//! kureha#361: what stays as it was beside the mail program's status file. kureha itself knows no
//! host and no permission of Google's, and mail in the form an outside program is to write it
//! (`docs/google-read.md`, section 2) is read as any mail is. That the DM about 24 hours without new
//! mail still comes with no status file is held by `mail_silent.rs`.
//!
//! All samples are made up.

use jiff::{SignedDuration, Timestamp};
use kureha::bot::{awaited, mail, needs_reply};
use kureha::store;
use std::path::{Path, PathBuf};

fn rust_files(dir: &Path, into: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_files(&path, into);
        } else if path.extension().is_some_and(|e| e == "rs") {
            into.push(path);
        }
    }
}

#[test]
fn the_source_names_no_host_and_no_permission_of_google() {
    let mut files = Vec::new();
    rust_files(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
        &mut files,
    );
    assert!(files.len() > 50, "the search of src/ found {}", files.len());
    for path in files {
        let text = std::fs::read_to_string(&path).unwrap().to_lowercase();
        for name in ["googleapis", "google.com", "gmail", "gwscli"] {
            assert!(!text.contains(name), "{} names {name}", path.display());
        }
    }
}

/// One message as the outside program writes it: Gmail's ids stand in for the sender's own.
fn put(folder: &Path, id: &str, thread: &str, from: &str, to: &str, date: &str) {
    let text = format!(
        "From: {from}\r\nTo: {to}\r\nDate: {date}\r\nSubject: Made-up {thread}\r\n\
         Message-ID: <{id}@gmail.invalid>\r\nReferences: <{thread}@gmail.invalid>\r\n\
         Content-Type: text/plain; charset=utf-8\r\n\r\nA made-up text.\r\n"
    );
    std::fs::write(folder.join("cur").join(id), text).unwrap();
}

#[test]
fn mail_in_the_outside_programs_form_is_awaited_or_asks_for_a_reply() {
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("mail-fetch-unset-form");
    let _ = std::fs::remove_dir_all(&root);
    let folder = root.join("mail");
    for sub in ["cur", "new"] {
        std::fs::create_dir_all(folder.join(sub)).unwrap();
    }
    let (me, other) = ("me@example.com", "bob@example.com");
    // One thread ends with the person's mail, the other with the other party's.
    let morning = "Sun, 20 Dec 2026 09:00:00 +0000";
    let noon = "Sun, 20 Dec 2026 12:00:00 +0000";
    put(&folder, "m1", "t-mine", other, me, morning);
    put(&folder, "m2", "t-mine", me, other, noon);
    put(&folder, "m3", "t-theirs", me, other, morning);
    put(&folder, "m4", "t-theirs", other, me, noon);

    let conn = store::open(&root.join("kureha.db")).unwrap();
    let now: Timestamp = "2026-12-20T13:00:00Z".parse().unwrap();
    let read = mail::read(&conn, 1, &folder, now).unwrap();
    assert_eq!(read.new, 4);

    let mine = [me.to_string()];
    let later = now + SignedDuration::from_hours(4 * 24);
    let awaited = awaited::awaited(&conn, 1, later, 3, &mine).unwrap();
    let subjects: Vec<_> = awaited
        .iter()
        .filter_map(|a| a.subject.as_deref())
        .collect();
    assert_eq!(subjects, ["Made-up t-mine"]);
    assert_eq!(needs_reply::unjudged(&conn, 1, &mine, later).unwrap(), 1);
}
