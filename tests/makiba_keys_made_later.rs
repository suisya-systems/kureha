//! kureha#272: two ways a key appears after the start that the names alone could miss. A real model
//! child runs under the isolation; a control outside it shows that the key opens by its path.

use kureha::bot::isolate::Isolation;
use kureha::bot::makiba_keys::MakibaKeys;
use kureha::bot::{ChildModel, Children, Model};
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
    let dir = fresh("key-letter-case");
    let key = dir.join("makiba/person.key");
    let isolation = start(&dir, &key);
    std::fs::create_dir(dir.join("Makiba")).unwrap();
    std::fs::write(dir.join("Makiba/Person.KEY"), "content-key").unwrap();
    assert_refused(&isolation, &dir, &key).await;
    assert_refused(&isolation, &dir, &dir.join("Makiba/Person.KEY")).await;
    let _ = std::fs::remove_dir_all(&dir);
}
