//! kureha#248: on Linux `kureha doctor` judges the settings file the systemd service reads, not
//! only the shell's environment, and prints no value of that file.

#![cfg(target_os = "linux")]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

fn scratch(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("kureha-doclinux-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn file(path: &Path, content: &str, mode: u32) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

/// A home with the token in its default place, `bin` with `makiba` and the model programs, and a
/// mail folder.
fn home(name: &str) -> PathBuf {
    let d = scratch(name);
    file(&d.join(".config/kureha/discord-token"), "t\n", 0o600);
    for program in ["makiba", "claude", "wrapper-value248"] {
        file(&d.join("bin").join(program), "#!/bin/sh\n", 0o755);
    }
    std::fs::create_dir_all(d.join("mail/cur")).unwrap();
    d
}

/// Settings that neither the model calls nor the mail lack anything of.
fn week(d: &Path) -> String {
    format!(
        "KUREHA_MONEY_CURRENCY=USD\nKUREHA_MONEY_CAP_DAY=1.00\nKUREHA_MONEY_CAP_MONTH=20.00\n\
         KUREHA_MODEL_NAME=m1\n\
         KUREHA_MODEL_PRICES='{{\"m1\":{{\"currency\":\"USD\",\"per_call\":\"0.02\"}}}}'\n\
         KUREHA_MAIL_DIR={}\nKUREHA_MAIL_SELF=me@example.com\n",
        d.join("mail").display()
    )
}

/// The whole output of `kureha doctor` in a shell that has none of the settings.
fn doctor(d: &Path) -> String {
    // A test fixture: it runs the built kureha binary, not product code (kureha#63).
    #[allow(clippy::disallowed_methods)]
    let out = Command::new(env!("CARGO_BIN_EXE_kureha"))
        .arg("doctor")
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", d)
        .env("KUREHA_DB", d.join("state/kureha.db"))
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn service_lines(out: &str) -> Vec<&str> {
    out.lines()
        .filter(|l| l.split_whitespace().nth(1) == Some("service:"))
        .collect()
}

/// Writes the settings file and returns the `service` line, which must be the only one.
fn judged(d: &Path, settings: &str) -> String {
    file(&d.join(".config/kureha/env"), settings, 0o600);
    let out = doctor(d);
    let lines = service_lines(&out);
    assert_eq!(lines.len(), 1, "{out}");
    // Every value a test marks as one that may not be printed holds `value248`.
    assert!(!out.contains("value248"), "{out}");
    lines[0].to_string()
}

#[test]
fn the_line_names_what_the_file_lacks_and_prints_no_value() {
    let d = home("lacks");
    let bin = d.join("bin");

    // No person id, a model command and a token file that are not there, and no `makiba`.
    let line = judged(
        &d,
        &format!(
            "KUREHA_MODEL=[\"model-value248\"]\nKUREHA_DISCORD_TOKEN_FILE=/nowhere/token-value248\n\
             CLAUDE_CODE_OAUTH_TOKEN=secret-value248\nPATH=/nowhere/path-value248\n\
             KUREHA_MAKIBA=on\n{}",
            week(&d)
        ),
    );
    assert!(line.starts_with("FAIL service:"), "{line}");
    for name in [
        "KUREHA_PERSON_ID",
        "KUREHA_MODEL",
        "KUREHA_DISCORD_TOKEN_FILE",
        "PATH にある makiba",
    ] {
        assert!(line.contains(name), "{name}: {line}");
    }

    // A model command with a tool left on, which the bot refuses.
    let line = judged(
        &d,
        &format!(
            "KUREHA_PERSON_ID=1\n\
             KUREHA_MODEL=[\"claude\",\"-p\",\"--tools\",\"Bash,value248\"]\nPATH={}\n{}",
            bin.display(),
            week(&d)
        ),
    );
    assert!(line.starts_with("FAIL service:"), "{line}");
    assert!(line.contains("KUREHA_MODEL"), "{line}");

    // One read as "cannot tell".
    let line = judged(
        &d,
        &format!(
            "KUREHA_PERSON_ID=1\nKUREHA_MODEL=[\"wrapper-value248\"]\nPATH={}\n{}",
            bin.display(),
            week(&d)
        ),
    );
    assert!(line.contains("KUREHA_MODEL_NO_TOOLS"), "{line}");
}

#[test]
fn a_filled_file_is_ok_and_read_as_a_user_service_reads_it() {
    let d = home("filled");
    // A systemd user service runs in the home: a relative `PATH` is read from there.
    let line = judged(
        &d,
        &format!(
            "KUREHA_PERSON_ID=1\n\
             KUREHA_MODEL=[\"claude\",\"-p\",\"--tools\",\"\",\"--strict-mcp-config\"]\n\
             PATH=bin\n{}",
            week(&d)
        ),
    );
    assert!(line.starts_with("ok   service:"), "{line}");
}

#[test]
fn an_installed_unit_with_no_settings_file_fails_and_neither_says_nothing() {
    let d = home("nofile");
    let out = doctor(&d);
    assert!(service_lines(&out).is_empty(), "{out}");

    file(&d.join(".config/systemd/user/kureha.service"), "", 0o644);
    let out = doctor(&d);
    let lines = service_lines(&out);
    assert_eq!(lines.len(), 1, "{out}");
    assert!(lines[0].starts_with("FAIL service:"), "{out}");
}
