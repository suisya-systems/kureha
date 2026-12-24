//! kureha#33: the doctor's executable and database checks ask the operating system, not the mode
//! bits alone; a failure stays on one line.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("kureha-probe-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn chmod(p: &Path, mode: u32) {
    std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode)).unwrap();
}

fn is_root() -> bool {
    unsafe { libc::geteuid() == 0 }
}

fn doctor(dir: &Path, model: &str, db: &Path, makiba_body: &str) -> String {
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let m = bin.join("makiba");
    std::fs::write(&m, format!("#!/bin/sh\n{makiba_body}\n")).unwrap();
    chmod(&m, 0o755);
    let token = dir.join("token");
    std::fs::write(&token, "tok\n").unwrap();
    chmod(&token, 0o600);
    // A test fixture: it runs the built kureha binary, not product code (kureha#63).
    #[allow(clippy::disallowed_methods)]
    let out = Command::new(env!("CARGO_BIN_EXE_kureha"))
        .arg("doctor")
        .env_clear()
        .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
        .env("HOME", dir)
        .env("KUREHA_DB", db)
        .env("KUREHA_DISCORD_TOKEN_FILE", &token)
        .env("KUREHA_PERSON_ID", "42")
        .env("KUREHA_MODEL", model)
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).into_owned()
}

const GOOD: &str = r#"echo '{"interface": 3, "model": {}}'"#;

#[test]
fn a_program_executable_only_by_others_is_not_executable() {
    if is_root() {
        return;
    }
    let dir = scratch("exec");
    let prog = dir.join("prog");
    std::fs::write(&prog, "#!/bin/sh\n").unwrap();
    chmod(&prog, 0o601);
    let model = format!("[\"{}\"]", prog.display());
    let out = doctor(&dir, &model, &dir.join("db/kureha.db"), GOOD);
    let _ = std::fs::remove_dir_all(&dir);
    assert!(
        out.lines()
            .any(|l| l.starts_with("FAIL KUREHA_MODEL") && l.contains("not an executable")),
        "{out}"
    );
}

#[test]
fn an_existing_database_in_a_folder_that_cannot_journal_fails() {
    if is_root() {
        return;
    }
    let dir = scratch("db");
    let state = dir.join("state");
    std::fs::create_dir_all(&state).unwrap();
    let db = state.join("kureha.db");
    // First run creates a current-schema database.
    let first = doctor(&dir, "[\"sh\"]", &db, GOOD);
    assert!(first.contains("ok   database"), "{first}");
    chmod(&state, 0o500);
    let out = doctor(&dir, "[\"sh\"]", &db, GOOD);
    chmod(&state, 0o700);
    let _ = std::fs::remove_dir_all(&dir);
    assert!(out.lines().any(|l| l.starts_with("FAIL database")), "{out}");
}

#[test]
fn a_multiline_failure_stays_on_one_line() {
    let dir = scratch("multi");
    let out = doctor(
        &dir,
        "[\"sh\"]",
        &dir.join("db/kureha.db"),
        "printf 'first\\nsecond\\n' >&2; exit 1",
    );
    let _ = std::fs::remove_dir_all(&dir);
    let lines: Vec<&str> = out.lines().collect();
    // macOS always has a `service` line, and it fails here: the home has no settings file.
    let service = usize::from(cfg!(target_os = "macos"));
    assert_eq!(lines.len(), 8 + service, "{out}");
    let service_fails = lines.iter().filter(|l| l.starts_with("FAIL service:"));
    assert_eq!(service_fails.count(), service, "{out}");
    assert!(
        lines
            .iter()
            .any(|l| l.starts_with("FAIL makiba") && l.contains("first second")),
        "{out}"
    );
}
