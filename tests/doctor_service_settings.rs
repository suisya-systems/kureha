//! kureha#256: `kureha doctor`'s `service` line judges the settings file's `KUREHA_DB` and
//! `KUREHA_MODEL_API_HOSTS`, also in a shell that did not load the file.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

const MODEL: &str = r#"["claude","-p","--tools","","--strict-mcp-config"]"#;

fn file(path: &Path, content: &str, mode: u32) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

/// A home with `bin` (`makiba`, `claude`), a mail folder and the token in its default place.
fn home(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("kureha-svcset-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    file(
        &d.join("bin/makiba"),
        "#!/bin/sh\necho '{\"interface\": 3, \"model\": {}}'\n",
        0o755,
    );
    file(&d.join("bin/claude"), "#!/bin/sh\n", 0o755);
    std::fs::create_dir_all(d.join("mail/cur")).unwrap();
    file(&d.join(".config/kureha/discord-token"), "t\n", 0o600);
    d
}

/// Every setting the service needs.
fn settings(d: &Path) -> String {
    format!(
        "PATH={}:/usr/bin:/bin\nKUREHA_PERSON_ID=1\nKUREHA_MODEL={MODEL}\n\
         KUREHA_MONEY_CURRENCY=USD\nKUREHA_MONEY_CAP_DAY=1.00\nKUREHA_MONEY_CAP_MONTH=20.00\n\
         KUREHA_MODEL_NAME=m1\n\
         KUREHA_MODEL_PRICES='{{\"m1\":{{\"currency\":\"USD\",\"per_call\":\"0.02\"}}}}'\n\
         KUREHA_MAIL_DIR={}\nKUREHA_MAIL_SELF=me@example.com\n",
        d.join("bin").display(),
        d.join("mail").display()
    )
}

/// The `service` line of `kureha doctor` with `file_text` as the settings file, in a shell that has
/// no setting but `shell`, and everything it printed with whether it exited zero.
fn doctor(d: &Path, file_text: &str, shell: &[(&str, &str)]) -> (String, String, bool) {
    // The file is where each system's `doctor` looks with no unit and no LaunchAgent installed.
    file(&d.join(".config/kureha/env"), file_text, 0o600);
    // A test fixture: it runs the built kureha binary, not product code (kureha#63).
    #[allow(clippy::disallowed_methods)]
    let out = Command::new(env!("CARGO_BIN_EXE_kureha"))
        .arg("doctor")
        .env_clear()
        .env("PATH", format!("{}:/usr/bin:/bin", d.join("bin").display()))
        .env("HOME", d)
        .envs(shell.iter().copied())
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stdout).into_owned();
    let service = said
        .lines()
        .find(|l| l.get(5..).is_some_and(|l| l.starts_with("service:")))
        .unwrap_or_else(|| panic!("no service line: {said}"))
        .to_string();
    (service, said, out.status.success())
}

/// A `KUREHA_DB` that is a folder fails the `service` line, which names the setting; the shell's
/// own database, at the default place, stays fine. A writable one changes nothing.
#[test]
fn a_database_the_service_cannot_open_fails_its_line() {
    let d = home("db");
    let (service, said, _) = doctor(&d, &settings(&d), &[]);
    assert!(service.starts_with("ok "), "{said}");
    // A relative path is read from where the service runs: the home under systemd, `/` under
    // launchd (so an absolute one there).
    let named = if cfg!(target_os = "linux") {
        PathBuf::from("db-in-home/kureha.db")
    } else {
        d.join("db-in-home/kureha.db")
    };
    let good = format!("{}KUREHA_DB={}\n", settings(&d), named.display());
    let (with_db, said, _) = doctor(&d, &good, &[]);
    assert_eq!(with_db, service, "{said}");
    assert!(d.join("db-in-home/kureha.db").is_file(), "{said}");

    std::fs::create_dir_all(d.join("folder256")).unwrap();
    let bad = format!(
        "{}KUREHA_DB={}\n",
        settings(&d),
        d.join("folder256").display()
    );
    let (service, said, ok) = doctor(&d, &bad, &[]);
    assert!(!ok, "{said}");
    assert!(service.starts_with("FAIL "), "{said}");
    assert!(service.contains("KUREHA_DB"), "{said}");
    assert!(said.contains("\nok   database: "), "{said}");
    if cfg!(target_os = "linux") {
        assert!(!said.contains("folder256"), "{said}");
    }
}

/// A `KUREHA_MODEL_API_HOSTS` of the file that does not read fails the `service` line also while
/// the shell has its own `KUREHA_MODEL`.
#[test]
fn bad_api_hosts_in_the_file_fail_its_line() {
    let d = home("hosts");
    let shell = [("KUREHA_MODEL", MODEL)];
    let (service, said, _) = doctor(&d, &settings(&d), &shell);
    assert!(service.starts_with("ok "), "{said}");
    let good = format!("{}KUREHA_MODEL_API_HOSTS=api.example.com\n", settings(&d));
    let (with_hosts, said, _) = doctor(&d, &good, &shell);
    assert_eq!(with_hosts, service, "{said}");

    let bad = format!("{}KUREHA_MODEL_API_HOSTS=secret256:443\n", settings(&d));
    let (service, said, ok) = doctor(&d, &bad, &shell);
    assert!(!ok, "{said}");
    assert!(service.starts_with("FAIL "), "{said}");
    assert!(service.contains("KUREHA_MODEL_API_HOSTS"), "{said}");
    if cfg!(target_os = "linux") {
        assert!(!said.contains("secret256"), "{said}");
    }
}
