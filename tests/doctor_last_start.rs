//! kureha#335: with two settings files that both read, doctor's `last start` line speaks of the
//! record of the one the service runs with. On macOS that is the file the installed LaunchAgent
//! names; elsewhere a LaunchAgent's file counts for nothing.

use kureha::{launchd, store};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

struct Case(PathBuf);

impl Drop for Case {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl Case {
    /// The `last start` lines of `kureha doctor`, from a shell whose own record is new.
    // `doctor` has a deadline for each wait, so it ends by itself.
    #[allow(clippy::disallowed_methods)]
    fn last_start(&self) -> Vec<String> {
        let out = Command::new(env!("CARGO_BIN_EXE_kureha"))
            .arg("doctor")
            .current_dir(&self.0)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", self.0.join("home"))
            .env("TMPDIR", std::env::temp_dir())
            .env("KUREHA_DB", self.0.join("shell.db"))
            .output()
            .unwrap();
        let said = String::from_utf8(out.stdout).unwrap();
        let of_it = |l: &&str| l.contains(" last start: ");
        said.lines().filter(of_it).map(String::from).collect()
    }

    /// A settings file that names a record of its own, whose last start is the event `kind`.
    fn settings(&self, file: &str, db: &str, kind: &str, why: &str) -> PathBuf {
        let db = self.0.join(db);
        let conn = store::open(&db).unwrap();
        store::append(&conn, jiff::Timestamp::now(), kind, why, "").unwrap();
        let file = self.0.join(file);
        write(&file, &format!("KUREHA_DB={}\n", db.display()));
        file
    }
}

fn write(path: &Path, content: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
}

#[test]
fn the_record_is_the_one_of_the_settings_file_the_service_runs_with() {
    let root = std::env::temp_dir().join(format!("kureha-335-two-files-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("home")).unwrap();
    let case = Case(root.canonicalize().unwrap());
    drop(store::open(&case.0.join("shell.db")).unwrap());

    // The file `kureha service install` would name now, and the one the installed agent names.
    case.settings(
        "home/.config/kureha/env",
        "default.db",
        "no_model",
        "unlisted",
    );
    let named = case.settings("elsewhere/env", "named.db", "no_model", "second_name");
    let plist = launchd::plist_file_in(Some(case.0.join("home").into())).unwrap();
    let text = launchd::plist_text(Path::new(env!("CARGO_BIN_EXE_kureha")), &named).unwrap();
    write(&plist, &text);

    let lines = case.last_start();
    assert_eq!(lines.len(), 1, "{lines:#?}");
    let start = "FAIL last start: サービスの記録では、";
    assert!(lines[0].starts_with(start), "{lines:#?}");
    let (said, not_said) = if cfg!(target_os = "macos") {
        ("ハードリンク", "中を確かめられません")
    } else {
        ("中を確かめられません", "ハードリンク")
    };
    assert!(lines[0].contains(said), "{lines:#?}");
    assert!(!lines[0].contains(not_said), "{lines:#?}");

    // The service's own record has a model again; the other file's still says that it has none.
    let of_service = if cfg!(target_os = "macos") {
        "named.db"
    } else {
        "default.db"
    };
    let conn = store::open(&case.0.join(of_service)).unwrap();
    store::append(&conn, jiff::Timestamp::now(), "model_again", "bot", "").unwrap();
    assert_eq!(case.last_start(), Vec::<String>::new());
}
