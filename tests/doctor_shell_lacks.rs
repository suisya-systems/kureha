//! kureha#251: where `kureha doctor` has a `service` line that judged the settings file, a setting
//! that only the shell lacks does not fail the command.

mod common;

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

fn file(path: &Path, content: &str, mode: u32) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

/// A home with `bin` (`makiba`, `claude`), a mail folder and the token in its default place.
fn home(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("kureha-shelllacks-{name}-{}", std::process::id()));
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
        "PATH={}:/usr/bin:/bin\nKUREHA_PERSON_ID=1\n\
         KUREHA_MODEL=[\"claude\",\"-p\",\"--tools\",\"\",\"--strict-mcp-config\"]\n\
         KUREHA_MONEY_CURRENCY=USD\nKUREHA_MONEY_CAP_DAY=1.00\nKUREHA_MONEY_CAP_MONTH=20.00\n\
         KUREHA_MODEL_NAME=m1\n\
         KUREHA_MODEL_PRICES='{{\"m1\":{{\"currency\":\"USD\",\"per_call\":\"0.02\"}}}}'\n\
         KUREHA_MAIL_DIR={}\nKUREHA_MAIL_SELF=me@example.com\n",
        d.join("bin").display(),
        d.join("mail").display()
    )
}

/// `kureha doctor` with `file_text` as the settings file, in a shell that has `shell` alone: what
/// it printed, and whether it exited zero.
fn doctor(d: &Path, file_text: &str, shell: &[(&str, &str)]) -> (String, bool) {
    file(&d.join(".config/kureha/env"), file_text, 0o600);
    // A test fixture: it runs the built kureha binary, not product code (kureha#63).
    #[allow(clippy::disallowed_methods)]
    let out = Command::new(env!("CARGO_BIN_EXE_kureha"))
        .arg("doctor")
        .env_clear()
        .env("PATH", format!("{}:/usr/bin:/bin", d.join("bin").display()))
        .env("HOME", d)
        .env("KUREHA_DB", d.join("state/kureha.db"))
        .envs(shell.iter().copied())
        .output()
        .unwrap();
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        out.status.success(),
    )
}

fn line<'a>(out: &'a str, what: &str) -> &'a str {
    out.lines()
        .find(|l| {
            l.get(5..)
                .is_some_and(|l| l.starts_with(&format!("{what}:")))
        })
        .unwrap_or_else(|| panic!("no {what} line: {out}"))
}

/// The line is a `WARN` that says it is about this shell and not the service.
fn about_the_shell(out: &str, what: &str) {
    let l = line(out, what);
    assert!(l.starts_with("WARN "), "{what}: {out}");
    assert!(
        l.contains("このシェル") && l.contains("サービスのことではありません"),
        "{what}: {out}"
    );
}

/// Whether this host can apply the model child's network bound; where `CI` is set, it must.
#[cfg(target_os = "linux")]
fn bound_applies(test: &str) -> bool {
    common::namespace_gate(test)
}

/// Whether this host can apply the model child's network bound; where `CI` is set, it must. On
/// macOS the bound takes a loopback listener, and `sandbox-exec` running `perl`: both are tried
/// here, not through the program's code.
#[cfg(not(target_os = "linux"))]
fn bound_applies(test: &str) -> bool {
    let listens = std::net::TcpListener::bind("127.0.0.1:0").is_ok();
    // A test fixture: the script does nothing and ends by itself.
    #[allow(clippy::disallowed_methods)]
    let sandboxes = Command::new("/usr/bin/sandbox-exec")
        .args(["-p", "(version 1)(allow default)", "--"])
        .args(["/usr/bin/perl", "-e", "1"])
        .status()
        .is_ok_and(|s| s.success());
    let applies = listens && sandboxes;
    assert!(
        applies || !common::ci_set(std::env::var_os("CI").as_deref()),
        "{test} cannot be left out in CI: listens {listens}, sandboxes {sandboxes}"
    );
    applies
}

#[test]
fn a_filled_settings_file_exits_zero_in_a_bare_shell() {
    // The model's network bound is applied too. Where this host cannot apply it (never in CI),
    // the model line alone fails, and with it the command.
    let bound = bound_applies("a_filled_settings_file_exits_zero_in_a_bare_shell");
    let d = home("filled");
    let (out, ok) = doctor(&d, &settings(&d), &[]);
    assert_eq!(ok, bound, "{out}");
    assert!(line(&out, "service").starts_with("ok "), "{out}");
    for what in ["KUREHA_PERSON_ID", "money settings", "mail"] {
        about_the_shell(&out, what);
    }
    if bound {
        about_the_shell(&out, "KUREHA_MODEL");
    } else {
        assert!(line(&out, "KUREHA_MODEL").starts_with("FAIL "), "{out}");
    }

    // The mail folders in the shell without the address, and a model variable named there and set
    // in the file alone.
    let mail = d.join("mail").display().to_string();
    let (out, ok) = doctor(
        &d,
        &format!("{}KUREHA_TEST_251=v\n", settings(&d)),
        &[
            ("KUREHA_MAIL_DIR", &mail),
            ("KUREHA_MODEL_ENV", "KUREHA_TEST_251"),
        ],
    );
    assert_eq!(ok, bound, "{out}");
    about_the_shell(&out, "mail");
    about_the_shell(&out, "KUREHA_MODEL_ENV");

    // A token file named in the settings file alone, with none in the default place.
    std::fs::rename(d.join(".config/kureha/discord-token"), d.join("token")).unwrap();
    let text = format!(
        "{}KUREHA_DISCORD_TOKEN_FILE={}\n",
        settings(&d),
        d.join("token").display()
    );
    let (out, ok) = doctor(&d, &text, &[]);
    assert_eq!(ok, bound, "{out}");
    about_the_shell(&out, "Discord token file");
}

#[test]
fn a_setting_the_service_lacks_fails_by_its_line() {
    let d = home("lacks");
    let (out, ok) = doctor(&d, &settings(&d).replace("KUREHA_PERSON_ID=1\n", ""), &[]);
    assert!(!ok, "{out}");
    let service = line(&out, "service");
    assert!(service.starts_with("FAIL "), "{out}");
    assert!(service.contains("KUREHA_PERSON_ID"), "{out}");
    about_the_shell(&out, "KUREHA_PERSON_ID");
}

#[test]
fn bad_api_hosts_in_the_file_fail_without_being_printed() {
    let d = home("hosts");
    let text = format!("{}KUREHA_MODEL_API_HOSTS=secret251:443\n", settings(&d));
    let (out, ok) = doctor(&d, &text, &[]);
    assert!(!ok, "{out}");
    let model = line(&out, "KUREHA_MODEL");
    assert!(model.starts_with("FAIL "), "{out}");
    assert!(model.contains("KUREHA_MODEL_API_HOSTS"), "{out}");
    assert!(!out.contains("secret251"), "{out}");
}

#[test]
fn what_is_not_a_missing_setting_still_fails() {
    let d = home("wrong");
    std::fs::create_dir_all(d.join("db-is-a-folder")).unwrap();
    file(&d.join("open-token"), "t\n", 0o644);
    let db = d.join("db-is-a-folder").display().to_string();
    let token = d.join("open-token").display().to_string();
    let (out, ok) = doctor(
        &d,
        &settings(&d),
        &[
            ("KUREHA_PERSON_ID", "abc"),
            ("KUREHA_MONEY_CAP_DAY", "five"),
            ("KUREHA_DISCORD_TOKEN_FILE", &token),
            ("KUREHA_DB", &db),
        ],
    );
    assert!(!ok, "{out}");
    for what in [
        "KUREHA_PERSON_ID",
        "money settings",
        "Discord token file",
        "database",
    ] {
        assert!(line(&out, what).starts_with("FAIL "), "{what}: {out}");
    }
}

#[cfg(target_os = "linux")]
#[test]
fn a_file_that_is_not_judged_leaves_the_shell_lines_as_they_were() {
    let d = home("unjudged");
    let (out, ok) = doctor(&d, "KUREHA_MODEL=[\"a\", \\\n\"b\"]\n", &[]);
    assert!(!ok, "{out}");
    assert!(line(&out, "service").starts_with("WARN "), "{out}");
    for what in ["KUREHA_PERSON_ID", "KUREHA_MODEL", "money settings"] {
        assert!(line(&out, what).starts_with("FAIL "), "{what}: {out}");
    }
}
