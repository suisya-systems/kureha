//! kureha#222: on macOS `kureha service install` writes a LaunchAgent that runs this executable's
//! `bot`, which reads the settings file itself and keeps its log bounded. What is held here is
//! built on every system.

use kureha::{doctor, launchd};
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("kureha-launchd-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn the_agent_runs_the_bot_at_login_and_again_after_a_failure_only() {
    let text = launchd::plist_text(
        Path::new("/opt/a & b/kureha"),
        Path::new("/home/p/.config/kureha/env"),
    )
    .unwrap();
    let flat: String = text.lines().map(str::trim).collect();
    for part in [
        "<key>Label</key><string>io.github.suisya-systems.kureha</string>",
        "<array><string>/opt/a &amp; b/kureha</string><string>bot</string>\
         <string>--env-file</string><string>/home/p/.config/kureha/env</string></array>",
        "<key>RunAtLoad</key><true/>",
        "<key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>",
        "<key>ThrottleInterval</key><integer>60</integer>",
    ] {
        assert!(flat.contains(part), "{part}\n{text}");
    }
    assert!(!text.contains("EnvironmentVariables"), "{text}");
    assert_eq!(
        launchd::env_file_of_plist(&text),
        Some(PathBuf::from("/home/p/.config/kureha/env"))
    );
}

#[test]
fn the_files_are_under_the_home() {
    assert_eq!(
        launchd::plist_file_in(Some("/h".into())).unwrap(),
        PathBuf::from("/h/Library/LaunchAgents/io.github.suisya-systems.kureha.plist")
    );
    assert_eq!(
        launchd::log_file_in(Some("/h".into())).unwrap(),
        PathBuf::from("/h/Library/Logs/kureha/kureha.log")
    );
    assert!(launchd::plist_file_in(None).is_err());
}

#[test]
fn install_prints_the_lines_and_uninstall_removes_the_file() {
    let d = tmp("roundtrip");
    let plist = d.join("Library/LaunchAgents/x y.plist");
    let env = d.join("env");
    std::fs::write(&env, "CLAUDE_CODE_OAUTH_TOKEN=secret-value\n").unwrap();
    let exe = Path::new("/opt/kureha");

    let said = launchd::install(&plist, exe, &env, &d.join("log"), 501).unwrap();
    for line in [
        "  launchctl enable gui/501/io.github.suisya-systems.kureha".to_string(),
        format!("  launchctl bootstrap gui/501 '{}'", plist.display()),
        "  launchctl bootout gui/501/io.github.suisya-systems.kureha".to_string(),
    ] {
        assert!(said.lines().any(|l| l == line), "{line}\n{said}");
    }
    let written = std::fs::read_to_string(&plist).unwrap();
    assert_eq!(written, launchd::plist_text(exe, &env).unwrap());
    assert!(!written.contains("secret-value"));

    for _ in 0..2 {
        let said = launchd::uninstall(&plist, 501).unwrap();
        assert!(
            said.contains("launchctl bootout gui/501/io.github.suisya-systems.kureha"),
            "{said}"
        );
        assert!(!plist.exists());
    }
}

#[test]
fn the_settings_file_is_read_as_systemd_reads_it() {
    let text = "# c\n; c\n\n A = 1 \r\nB=[\"claude\",\"-p\",\"--tools\",\"\"]\nC=a\\ b\\ \n\
                D='x \\n \"y\"'\nE=\"q\\\"\\\\\\$\\n\"\nF=\nA=2\n";
    let want = [
        ("A", "1"),
        ("B", "[\"claude\",\"-p\",\"--tools\",\"\"]"),
        ("C", "a b "),
        ("D", "x \\n \"y\""),
        ("E", "q\"\\$\\n"),
        ("F", ""),
        ("A", "2"),
    ];
    let got = launchd::parse_env(text).unwrap();
    let got: Vec<(&str, &str)> = got.iter().map(|(n, v)| (n.as_str(), v.as_str())).collect();
    assert_eq!(got, want);
}

#[test]
fn a_line_read_differently_refuses_the_file_without_saying_what_it_holds() {
    for bad in [
        "secret-value",
        "K=secret-value\\",
        "K='secret-value",
        "K=\"secret-value",
        "K=\"secret-value\" more",
        "1K=secret-value",
        "export K=secret-value",
        "# secret-value \\",
        "K=secret\rvalue",
        "K=secret-value\0",
    ] {
        let err = launchd::parse_env(&format!("A=1\n{bad}\n"))
            .unwrap_err()
            .to_string();
        assert!(err.contains("2行目"), "{bad:?}: {err}");
        assert!(!err.contains("secret"), "{err}");
    }
    assert!(launchd::read_env_file(&tmp("noenv").join("env")).is_err());
}

#[test]
fn the_log_never_passes_its_limit() {
    let d = tmp("log");
    let path = d.join("logs/kureha.log");
    let before = d.join("logs/kureha.log.1");
    std::fs::create_dir_all(d.join("logs")).unwrap();
    std::fs::write(
        &path,
        [b'a'; 250]
            .iter()
            .chain(b"end")
            .copied()
            .collect::<Vec<_>>(),
    )
    .unwrap();
    std::fs::write(&before, [b'b'; 250]).unwrap();
    let len = |p: &Path| std::fs::metadata(p).unwrap().len();

    let mut log = launchd::BoundedLog::open(&path, 100).unwrap();
    assert!(len(&path) <= 100 && len(&before) <= 100);
    assert!(std::fs::read(&path).unwrap().ends_with(b"end"));
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    log.write_all(&[b'c'; 1234]).unwrap();
    assert!(len(&path) <= 100 && len(&before) <= 100);
    for i in 0..100 {
        writeln!(log, "line {i}").unwrap();
        assert!(len(&path) <= 100 && len(&before) <= 100);
    }
    assert!(
        std::fs::read_to_string(&path)
            .unwrap()
            .ends_with("line 99\n")
    );
}

fn program(dir: &Path, name: &str) {
    std::fs::create_dir_all(dir).unwrap();
    let p = dir.join(name);
    std::fs::write(&p, "#!/bin/sh\n").unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn doctor_says_what_the_service_would_be_missing() {
    let d = tmp("doctor");
    let home = d.join("home");
    let env = d.join("env");
    let bin = d.join("bin");
    program(&bin, "makiba");
    program(&bin, "model-of-kureha-222");
    let token = home.join(".config/kureha/discord-token");
    std::fs::create_dir_all(token.parent().unwrap()).unwrap();
    std::fs::write(&token, "secret-token\n").unwrap();
    std::fs::set_permissions(&token, std::fs::Permissions::from_mode(0o600)).unwrap();
    let check = || doctor::service(Some(home.clone().into()), &env);
    // With the money settings, without which no model is ever called (kureha#235).
    let settings = format!(
        "KUREHA_PERSON_ID=1\nKUREHA_MODEL=[\"model-of-kureha-222\"]\nPATH={}\n\
         KUREHA_MODEL_NO_TOOLS=model-of-kureha-222\n\
         KUREHA_MONEY_CURRENCY=USD\nKUREHA_MONEY_CAP_DAY=1.00\n\
         KUREHA_MONEY_CAP_MONTH=20.00\nKUREHA_MODEL_NAME=m1\n\
         KUREHA_MODEL_PRICES='{{\"m1\":{{\"currency\":\"USD\",\"per_call\":\"0.02\"}}}}'\n",
        bin.display()
    );

    std::fs::write(&env, &settings).unwrap();
    let c = check();
    assert!(c.passed(), "{}", c.line());

    // launchd's own PATH holds neither program.
    std::fs::write(
        &env,
        "KUREHA_PERSON_ID=1\nKUREHA_MODEL=[\"model-of-kureha-222\"]\nKUREHA_MAKIBA=on\n",
    )
    .unwrap();
    let line = check().line();
    assert!(line.starts_with("FAIL service:"), "{line}");
    assert!(
        line.contains("model-of-kureha-222") && line.contains("PATH にある makiba"),
        "{line}"
    );

    std::fs::write(&env, format!("PATH={}\n", bin.display())).unwrap();
    let line = check().line();
    assert!(
        line.contains("KUREHA_PERSON_ID") && line.contains("KUREHA_MODEL"),
        "{line}"
    );

    // The token is looked for where the service would, not where the shell has one.
    let elsewhere = d.join("no-token");
    std::fs::write(
        &env,
        format!(
            "{settings}KUREHA_DISCORD_TOKEN_FILE={}\n",
            elsewhere.display()
        ),
    )
    .unwrap();
    let line = check().line();
    assert!(
        line.starts_with("FAIL") && line.contains("no-token"),
        "{line}"
    );
    assert!(!line.contains("secret-token"), "{line}");

    std::fs::remove_file(&env).unwrap();
    assert!(!check().passed());
}
