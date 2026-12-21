//! kureha#161: `kureha doctor` says the declaration of KUREHA_MODEL_NO_TOOLS on its model line.
//! Stand-in programs are only found and checked for being executable; none is run.

mod common;

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Command;

fn doctor(name: &str, model: &str, no_tools: Option<&str>) -> String {
    let dir = std::env::temp_dir().join(format!("kureha-notools-{name}-{}", std::process::id()));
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
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_kureha"));
    cmd.arg("doctor")
        .env_clear()
        .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
        .env("HOME", &dir)
        .env("KUREHA_DB", dir.join("db/kureha.db"))
        .env("KUREHA_DISCORD_TOKEN_FILE", &token)
        .env("KUREHA_PERSON_ID", "42")
        .env("KUREHA_MODEL", model);
    if let Some(v) = no_tools {
        cmd.env("KUREHA_MODEL_NO_TOOLS", v);
    }
    // A test fixture: it runs the built kureha binary, not product code (kureha#63).
    #[allow(clippy::disallowed_methods)]
    let out = cmd.output().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn model_line(out: &str) -> &str {
    out.lines()
        .find(|l| l.contains("KUREHA_MODEL:"))
        .unwrap_or_else(|| panic!("no KUREHA_MODEL line: {out}"))
}

#[test]
fn a_declared_program_passes_and_the_declaration_is_said() {
    if !common::namespace_gate("a_declared_program_passes_and_the_declaration_is_said") {
        return;
    }
    let out = doctor("declared", r#"["wrapper","-p"]"#, Some("wrapper"));
    let line = model_line(&out);
    assert!(line.starts_with("ok   KUREHA_MODEL"), "{out}");
    assert!(line.contains("宣言"), "{out}");
    assert!(line.contains("KUREHA_MODEL_NO_TOOLS"), "{out}");
    assert!(!line.contains("切ってあります"), "{out}");
}

#[test]
fn an_undeclared_program_warns_and_names_the_setting() {
    if !common::namespace_gate("an_undeclared_program_warns_and_names_the_setting") {
        return;
    }
    let out = doctor("undeclared", r#"["wrapper","-p"]"#, None);
    let line = model_line(&out);
    assert!(line.starts_with("WARN KUREHA_MODEL"), "{out}");
    assert!(line.contains("kureha bot は起動しません"), "{out}");
    assert!(line.contains("KUREHA_MODEL_NO_TOOLS に wrapper"), "{out}");
}

#[test]
fn claude_gets_no_declaration_advice() {
    if !common::namespace_gate("claude_gets_no_declaration_advice") {
        return;
    }
    let out = doctor("claude", r#"["claude","-p","--tools",""]"#, Some("claude"));
    let line = model_line(&out);
    assert!(line.starts_with("WARN KUREHA_MODEL"), "{out}");
    assert!(line.contains("--strict-mcp-config"), "{out}");
    assert!(line.contains("claude には使えません"), "{out}");
    assert!(!line.contains("KUREHA_MODEL_NO_TOOLS に"), "{out}");
}
