//! kureha#341, on macOS: the service writes the outside program's folder into the record before it
//! opens its log, so a log that cannot be made leaves no folder unknown. `--env-file` is the form
//! launchd starts the bot by, on macOS alone.

#![cfg(target_os = "macos")]

use std::path::Path;
use std::process::Command;

fn write(path: &Path, content: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

// The built program: its log cannot be made, so it stops by itself.
#[allow(clippy::disallowed_methods)]
#[test]
fn a_service_whose_log_cannot_be_made_leaves_the_folder_in_the_record() {
    let root = std::env::temp_dir().join(format!("kureha-early-log-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("desk")).unwrap();
    let root = root.canonicalize().unwrap();
    let (desk, db) = (root.join("desk"), root.join("store/kureha.db"));
    // A file where the log's folder belongs.
    write(&root.join("home/Library/Logs"), "");
    let env_file = root.join("env");
    let settings = format!(
        "KUREHA_DESK_DIR={}\nKUREHA_DB={}\n",
        desk.display(),
        db.display()
    );
    write(&env_file, &settings);
    let out = Command::new(env!("CARGO_BIN_EXE_kureha"))
        .args(["bot".as_ref(), "--env-file".as_ref(), env_file.as_os_str()])
        .env_clear()
        .env("HOME", root.join("home"))
        .env("TMPDIR", std::env::temp_dir())
        .output()
        .unwrap();
    let said = String::from_utf8(out.stderr).unwrap();
    let rows = db.exists().then(|| {
        let conn = kureha::store::open(&db).unwrap();
        conn.query_row("SELECT group_concat(path) FROM desk_folder", [], |r| {
            r.get::<_, Option<String>>(0)
        })
        .unwrap()
    });
    let _ = std::fs::remove_dir_all(&root);
    assert!(!out.status.success(), "the bot started: {said}");
    assert_eq!(rows.flatten().as_deref(), desk.to_str(), "{said}");
    assert!(said.contains("この kureha の記録にあります"), "{said}");
}
