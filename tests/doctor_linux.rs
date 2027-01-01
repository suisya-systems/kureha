//! kureha#248: on Linux `kureha doctor` judges the settings file the systemd service reads, not
//! only the shell's environment, and prints no value of that file.
//!
//! kureha#459: it fails on the `KUREHA_MODEL` line where the kernel cannot isolate the model child.

#![cfg(target_os = "linux")]

mod common;

use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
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

/// Makes `command` run as on a kernel without Landlock: a seccomp filter answers the call that
/// asks for it with ENOSYS.
fn without_landlock(command: &mut Command) {
    // The classic BPF instructions used here, as `src/bot/netns.rs` names them.
    const LD_W_ABS: u16 = 0x20;
    const JEQ_K: u16 = 0x15;
    const RET_K: u16 = 0x06;
    let op = |code: u16, jt: u8, jf: u8, k: u32| libc::sock_filter { code, jt, jf, k };
    let filter = [
        // The system call's number, the first word of what a filter is given.
        op(LD_W_ABS, 0, 0, 0),
        op(JEQ_K, 0, 1, libc::SYS_landlock_create_ruleset as u32),
        op(RET_K, 0, 0, libc::SECCOMP_RET_ERRNO | libc::ENOSYS as u32),
        op(RET_K, 0, 0, libc::SECCOMP_RET_ALLOW),
    ];
    // SAFETY: between fork and exec it makes two system calls, on memory made before the fork.
    unsafe {
        command.pre_exec(move || {
            let program = libc::sock_fprog {
                len: filter.len() as u16,
                filter: filter.as_ptr().cast_mut(),
            };
            if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0
                || libc::prctl(libc::PR_SET_SECCOMP, libc::SECCOMP_MODE_FILTER, &program) != 0
            {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

/// The `KUREHA_MODEL` line, which must be the only one, of a `kureha doctor` whose shell has
/// `shell` for settings.
fn model_line(d: &Path, landlock: bool, shell: &[(&str, &str)]) -> String {
    let mut command = Command::new(env!("CARGO_BIN_EXE_kureha"));
    command
        .arg("doctor")
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", d)
        .env("KUREHA_DB", d.join("state/kureha.db"))
        .envs(shell.iter().copied());
    if !landlock {
        without_landlock(&mut command);
    }
    // A test fixture: it runs the built kureha binary, not product code (kureha#63).
    #[allow(clippy::disallowed_methods)]
    let out = command.output().unwrap();
    let out = String::from_utf8_lossy(&out.stdout).into_owned();
    let lines: Vec<&str> = out
        .lines()
        .filter(|l| l.split_whitespace().nth(1) == Some("KUREHA_MODEL:"))
        .collect();
    assert_eq!(lines.len(), 1, "{out}");
    lines[0].to_string()
}

#[test]
fn the_model_line_fails_on_a_kernel_that_cannot_isolate_the_model() {
    let d = home("nolandlock");
    let set: &[(&str, &str)] = &[
        ("KUREHA_MODEL", r#"["/bin/echo"]"#),
        ("KUREHA_MODEL_NO_TOOLS", "/bin/echo"),
    ];
    let cannot = |line: &str| {
        assert!(line.starts_with("FAIL KUREHA_MODEL:"), "{line}");
        // The start's own words, and the ABI it needs.
        assert!(
            line.contains("モデルの子プロセスを隔離（Landlock）できませんでした"),
            "{line}"
        );
        assert!(line.contains("ABI 3"), "{line}");
    };

    cannot(&model_line(&d, false, set));

    // A shell with no model command, beside a settings file that has one: the `service` line
    // decides what the shell lacks, and this is not a matter of the shell.
    file(
        &d.join(".config/kureha/env"),
        &format!(
            "KUREHA_PERSON_ID=1\n\
             KUREHA_MODEL=[\"claude\",\"-p\",\"--tools\",\"\",\"--strict-mcp-config\"]\n\
             PATH=bin\n{}",
            week(&d)
        ),
        0o600,
    );
    cannot(&model_line(&d, false, &[]));

    // The kernel as it is. This alone comes to the network bound.
    if common::namespace_gate("the_model_line_fails_on_a_kernel_that_cannot_isolate_the_model") {
        let line = model_line(&d, true, set);
        assert!(line.starts_with("ok   KUREHA_MODEL:"), "{line}");
    }
}
