//! kureha#156: `kureha doctor` says whether the model child runs with its web fetch, web search
//! and shell tools off. A `claude` stand-in is only found and checked for being executable; it
//! is never run (nor is any real model program).

mod common;

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Command;

fn doctor(name: &str, model: &str) -> String {
    let dir = std::env::temp_dir().join(format!("kureha-tools-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let exec = |p: PathBuf, body: &str| {
        std::fs::write(&p, body).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    };
    exec(
        bin.join("makiba"),
        "#!/bin/sh\necho '{\"interface\": 3, \"model\": {}}'\n",
    );
    exec(bin.join("claude"), "#!/bin/sh\nexit 1\n");
    exec(bin.join("wrapper"), "#!/bin/sh\nexit 1\n");
    let token = dir.join("token");
    std::fs::write(&token, "tok\n").unwrap();
    std::fs::set_permissions(&token, std::fs::Permissions::from_mode(0o600)).unwrap();
    // A test fixture: it runs the built kureha binary, not product code (kureha#63).
    #[allow(clippy::disallowed_methods)]
    let out = Command::new(env!("CARGO_BIN_EXE_kureha"))
        .arg("doctor")
        .env_clear()
        .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
        .env("HOME", &dir)
        .env("KUREHA_DB", dir.join("db/kureha.db"))
        .env("KUREHA_DISCORD_TOKEN_FILE", &token)
        .env("KUREHA_PERSON_ID", "42")
        .env("KUREHA_MODEL", model)
        .output()
        .unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn model_line(out: &str) -> &str {
    out.lines()
        .find(|l| l.contains("KUREHA_MODEL"))
        .unwrap_or_else(|| panic!("no KUREHA_MODEL line: {out}"))
}

#[test]
fn tools_left_on_fail_and_name_what_is_missing() {
    if !common::namespace_gate("tools_left_on_fail_and_name_what_is_missing") {
        return;
    }
    let out = doctor("on", r#"["claude","-p"]"#);
    let line = model_line(&out);
    assert!(line.starts_with("FAIL KUREHA_MODEL"), "{out}");
    assert!(line.contains("切ってありません"), "{out}");
    assert!(line.contains("--tools"), "{out}");
}

#[test]
fn a_deny_list_that_leaves_one_tool_is_still_on() {
    if !common::namespace_gate("a_deny_list_that_leaves_one_tool_is_still_on") {
        return;
    }
    let out = doctor(
        "partial",
        r#"["claude","-p","--disallowedTools","Bash","WebFetch","--strict-mcp-config"]"#,
    );
    let line = model_line(&out);
    assert!(line.starts_with("FAIL KUREHA_MODEL"), "{out}");
    assert!(line.contains("WebSearch"), "{out}");
}

#[test]
fn tools_off_pass_and_name_the_setting() {
    if !common::namespace_gate("tools_off_pass_and_name_the_setting") {
        return;
    }
    for (name, model, setting) in [
        (
            "off-tools",
            r#"["claude","-p","--tools","","--strict-mcp-config"]"#,
            "--tools",
        ),
        (
            "off-deny",
            r#"["claude","-p","--disallowedTools","Bash","WebFetch","WebSearch","--strict-mcp-config"]"#,
            "--disallowedTools",
        ),
    ] {
        let out = doctor(name, model);
        let line = model_line(&out);
        assert!(line.starts_with("ok   KUREHA_MODEL"), "{out}");
        assert!(line.contains("切ってあります"), "{out}");
        assert!(line.contains(setting), "{out}");
        assert!(!line.contains("判定できません"), "{out}");
    }
}

#[test]
fn what_it_cannot_read_is_never_reported_as_off() {
    if !common::namespace_gate("what_it_cannot_read_is_never_reported_as_off") {
        return;
    }
    for (name, model, why) in [
        ("wrapper", r#"["wrapper","-p"]"#, "wrapper"),
        (
            "flag",
            r#"["claude","-p","--tools","","--strict-mcp-config","--dangerously-skip-permissions"]"#,
            "--dangerously-skip-permissions",
        ),
        (
            "mcp",
            r#"["claude","-p","--tools",""]"#,
            "--strict-mcp-config",
        ),
        ("list", r#"["claude","-p","--tools","Read"]"#, "Read"),
    ] {
        let out = doctor(name, model);
        let line = model_line(&out);
        assert!(line.starts_with("WARN KUREHA_MODEL"), "{out}");
        assert!(line.contains("判定できません"), "{out}");
        assert!(line.contains(why), "{out}");
        assert!(!line.contains("切ってあります"), "{out}");
        assert!(!line.starts_with("ok"), "{out}");
    }
}
