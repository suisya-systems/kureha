//! kureha#33: `kureha doctor` names everything missing in one run, prints no token, and exits
//! non-zero when any check failed. makiba is a stand-in script; nothing calls Discord.

mod common;

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const TOKEN: &str = "super-secret-token-value";

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("kureha-doctor-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn script(path: &Path, body: &str) {
    std::fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// Runs `kureha doctor` with only the given settings; the fake makiba prints `makiba_out`.
fn doctor(name: &str, envs: &[(&str, &str)], token_mode: u32, makiba_out: &str) -> Output {
    let dir = scratch(name);
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    script(&bin.join("makiba"), &format!("echo '{makiba_out}'"));
    let token = dir.join("token");
    std::fs::write(&token, format!("{TOKEN}\n")).unwrap();
    std::fs::set_permissions(&token, std::fs::Permissions::from_mode(token_mode)).unwrap();
    // A test fixture: it runs the built kureha binary, not product code (kureha#63).
    #[allow(clippy::disallowed_methods)]
    let out = Command::new(env!("CARGO_BIN_EXE_kureha"))
        .arg("doctor")
        .env_clear()
        .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
        .env("HOME", &dir)
        .env("KUREHA_DB", dir.join("state/kureha.db"))
        .env("KUREHA_DISCORD_TOKEN_FILE", &token)
        .envs(envs.iter().copied())
        .output()
        .unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    out
}

const GOOD_MAKIBA: &str = r#"{"interface": 3, "model": {}}"#;

/// The money settings without which no model is ever called (kureha#235).
const MONEY: [(&str, &str); 5] = [
    ("KUREHA_MONEY_CURRENCY", "USD"),
    ("KUREHA_MONEY_CAP_DAY", "1.00"),
    ("KUREHA_MONEY_CAP_MONTH", "20.00"),
    ("KUREHA_MODEL_NAME", "m1"),
    (
        "KUREHA_MODEL_PRICES",
        r#"{"m1":{"currency":"USD","per_call":"0.02"}}"#,
    ),
];

fn text(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

#[test]
fn two_missing_settings_are_both_named_in_one_run() {
    let out = doctor("two-missing", &[], 0o600, GOOD_MAKIBA);
    let all = text(&out);
    assert!(!out.status.success(), "{all}");
    assert!(all.contains("KUREHA_PERSON_ID"), "{all}");
    assert!(all.contains("KUREHA_MODEL"), "{all}");
    // It went on past the failures: the checks after them ran and passed.
    let ok_lines: Vec<&str> = all.lines().filter(|l| l.starts_with("ok")).collect();
    assert!(ok_lines.iter().any(|l| l.contains("token")), "{all}");
    assert!(
        ok_lines
            .iter()
            .any(|l| l.starts_with("ok   makiba: ") && l.contains("画面を読めました")),
        "{all}"
    );
    assert!(ok_lines.iter().any(|l| l.contains("database")), "{all}");
    assert!(!all.contains(TOKEN), "{all}");
}

#[test]
fn everything_in_place_passes_and_exits_zero() {
    if !common::namespace_gate("everything_in_place_passes_and_exits_zero") {
        return;
    }
    let mut envs = vec![
        ("KUREHA_PERSON_ID", "42"),
        ("KUREHA_MODEL", r#"["sh","-c","true"]"#),
        ("KUREHA_MODEL_NO_TOOLS", "sh"),
    ];
    envs.extend(MONEY);
    let out = doctor("all-ok", &envs, 0o600, GOOD_MAKIBA);
    let all = text(&out);
    assert!(out.status.success(), "{all}");
    assert!(!all.lines().any(|l| l.starts_with("FAIL")), "{all}");
    assert!(!all.contains(TOKEN), "{all}");
}

#[test]
fn an_open_token_file_a_wrong_interface_and_a_missing_model_program_all_fail() {
    let mut envs = vec![
        ("KUREHA_PERSON_ID", "42"),
        ("KUREHA_MODEL", r#"["no-such-program-kureha"]"#),
    ];
    envs.extend(MONEY);
    let out = doctor("bad", &envs, 0o644, r#"{"interface": 4}"#);
    let all = text(&out);
    assert!(!out.status.success(), "{all}");
    let fails: Vec<&str> = all.lines().filter(|l| l.starts_with("FAIL")).collect();
    // macOS always has a `service` line, and it fails here: the home has no settings file.
    let service = usize::from(cfg!(target_os = "macos"));
    assert_eq!(fails.len(), 3 + service, "{all}");
    let service_fails = fails.iter().filter(|l| l.starts_with("FAIL service:"));
    assert_eq!(service_fails.count(), service, "{all}");
    assert!(all.contains("no-such-program-kureha"), "{all}");
    assert!(all.contains("interface 4"), "{all}");
    assert!(all.contains("reads interface 3"), "{all}");
    assert!(!all.contains(TOKEN), "{all}");
}
