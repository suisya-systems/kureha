//! kureha#272: ways a key appears after the start that its name alone could miss, and what the rule
//! for a key must leave as it was. A real model child runs under the isolation; a control outside it
//! shows that a key opens by its path.

mod common;

use kureha::bot::isolate::Isolation;
use kureha::bot::makiba_keys::MakibaKeys;
use kureha::bot::{ChildModel, Children, Model};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

const REFUSED: &str = if cfg!(target_os = "macos") {
    "Operation not permitted"
} else {
    "Permission denied"
};

/// A fresh folder by its real path, with a DB and a plain file.
fn fresh(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("kureha-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(d.join("db")).unwrap();
    std::fs::write(d.join("db/kureha.db"), "db").unwrap();
    std::fs::write(d.join("notes"), "content-plain").unwrap();
    d.canonicalize().unwrap()
}

fn start(dir: &Path, key: &Path) -> Isolation {
    let keys = MakibaKeys::found(|n| (n == "MAKIBA_PERSON_KEY").then(|| key.into()));
    Isolation::for_paths_and_keys(&dir.join("db/kureha.db"), &[], &keys).unwrap()
}

/// What a model child says when it reads `path`.
async fn child_reads(isolation: &Isolation, path: &Path) -> String {
    let read = "LC_ALL=C /bin/cat \"$1\" 2>&1; echo \" status $?\"";
    let argv = ["/bin/sh", "-c", read, "sh", path.to_str().unwrap()];
    ChildModel::isolated(argv.map(String::from).into(), isolation.clone())
        .ask_within(
            &Arc::new(Children::new()),
            String::new(),
            Duration::from_secs(20),
        )
        .await
        .unwrap()
}

async fn assert_refused(isolation: &Isolation, dir: &Path, key: &Path) {
    assert_eq!(std::fs::read_to_string(key).unwrap(), "content-key");
    let said = child_reads(isolation, key).await;
    assert!(said.contains(REFUSED), "{said}");
    assert!(!said.contains("content-key"), "{said}");
    let said = child_reads(isolation, &dir.join("notes")).await;
    assert!(said.contains("content-plain status 0"), "{said}");
}

#[tokio::test]
async fn a_key_made_in_the_place_of_a_folder_is_refused() {
    if !common::sandbox_gate("a_key_made_in_the_place_of_a_folder_is_refused") {
        return;
    }
    let dir = fresh("key-for-folder");
    let key = dir.join("person.key");
    std::fs::create_dir(&key).unwrap();
    let isolation = start(&dir, &key);
    assert_eq!(isolation.protected_person_key(), None);
    std::fs::remove_dir(&key).unwrap();
    std::fs::write(&key, "content-key").unwrap();
    assert_refused(&isolation, &dir, &key).await;
    let _ = std::fs::remove_dir_all(&dir);
}

// macOS volumes ignore letter case by default, its sandbox does not.
#[cfg(target_os = "macos")]
#[tokio::test]
async fn a_key_made_in_another_letter_case_is_refused() {
    if !common::sandbox_gate("a_key_made_in_another_letter_case_is_refused") {
        return;
    }
    let dir = fresh("key-letter-case");
    let key = dir.join("makiba/person.key");
    let isolation = start(&dir, &key);
    std::fs::create_dir(dir.join("Makiba")).unwrap();
    std::fs::write(dir.join("Makiba/Person.KEY"), "content-key").unwrap();
    assert_refused(&isolation, &dir, &dir.join("Makiba/Person.KEY")).await;
    // A volume can be made to heed letter case; the key's own path then opens nothing.
    if key.exists() {
        assert_refused(&isolation, &dir, &key).await;
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn names_like_an_ascii_keys_stay_readable() {
    if !common::sandbox_gate("names_like_an_ascii_keys_stay_readable") {
        return;
    }
    let dir = fresh("key-names");
    let others = ["personXkey", "資料.key"];
    for name in others {
        std::fs::write(dir.join(name), "content-plain").unwrap();
    }
    let key = dir.join("person.key");
    let isolation = start(&dir, &key);
    std::fs::write(&key, "content-key").unwrap();
    assert_refused(&isolation, &dir, &key).await;
    for name in others {
        let said = child_reads(&isolation, &dir.join(name)).await;
        assert!(said.contains("content-plain status 0"), "{name}: {said}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

// A key's path with characters outside ASCII, made as it is looked for, in another letter case and
// in the other Unicode form. A plain file outside the key's folder is read each time.
#[tokio::test]
async fn a_key_with_a_name_outside_ascii_is_refused_however_it_is_made() {
    if !common::sandbox_gate("a_key_with_a_name_outside_ascii_is_refused_however_it_is_made") {
        return;
    }
    for (i, (looked_for, made)) in [
        ("keys/a鍵", "keys/a鍵"),
        ("keys/a鍵", "keys/A鍵"),
        ("keys/\u{e9}.key", "keys/\u{c9}.key"),
        ("keys/\u{e9}.key", "keys/e\u{301}.key"),
        ("keys/e\u{301}.key", "keys/\u{e9}.key"),
        ("a鍵山/person.key", "a鍵山/person.key"),
        ("a鍵山/person.key", "A鍵山/Person.key"),
        ("\u{e9}/person.key", "e\u{301}/person.key"),
    ]
    .into_iter()
    .enumerate()
    {
        let dir = fresh(&format!("key-outside-ascii-{i}"));
        let (key, made) = (dir.join(looked_for), dir.join(made));
        let isolation = start(&dir, &key);
        std::fs::create_dir(made.parent().unwrap()).unwrap();
        std::fs::write(&made, "content-key").unwrap();
        // Another file where the volume tells the two names apart (Linux): then it is no key.
        if key.exists() {
            assert_refused(&isolation, &dir, &key).await;
            assert_refused(&isolation, &dir, &made).await;
        } else {
            println!("not applicable on this volume: {looked_for:?} made as {made:?}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[tokio::test]
async fn a_key_folder_this_user_may_not_enter_does_not_stop_the_start() {
    if !common::sandbox_gate("a_key_folder_this_user_may_not_enter_does_not_stop_the_start") {
        return;
    }
    let dir = fresh("key-folder-shut");
    let folder = dir.join("makiba");
    std::fs::create_dir(&folder).unwrap();
    std::fs::write(folder.join("else"), "e").unwrap();
    let mode = |m| std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(m)).unwrap();
    for shut in [0o400, 0o000] {
        mode(shut);
        // Root enters any folder.
        let entered = std::fs::metadata(folder.join("else")).is_ok();
        let isolation = start(&dir, &folder.join("person.key"));
        assert_eq!(isolation.protected_person_key().is_some(), entered);
    }
    mode(0o700);
    let _ = std::fs::remove_dir_all(&dir);
}
