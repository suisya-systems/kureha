//! kureha#161: `kureha bot` does not start unless KUREHA_MODEL is read as "tools off" (the
//! reader of `kureha doctor`, #156), or names a program other than `claude` that the person
//! declared in KUREHA_MODEL_NO_TOOLS. The gate is the first thing the bot reads: with no person
//! id and no token, a command that passes it stops at the person id. No model is run.

use std::process::Command;

/// Runs `kureha bot` with only these variables; returns (success, stderr).
fn bot(model: &str, no_tools: Option<&str>) -> (bool, String) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_kureha"));
    cmd.arg("bot").env_clear().env("KUREHA_MODEL", model);
    if let Some(v) = no_tools {
        cmd.env("KUREHA_MODEL_NO_TOOLS", v);
    }
    // A test fixture: it runs the built kureha binary, not product code (kureha#63).
    #[allow(clippy::disallowed_methods)]
    let out = cmd.output().unwrap();
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

const NEXT: &str = "KUREHA_PERSON_ID is not set";

fn refused(model: &str, no_tools: Option<&str>) -> String {
    let (ok, err) = bot(model, no_tools);
    assert!(!ok, "{err}");
    assert!(err.contains("kureha bot を起動しません"), "{err}");
    assert!(!err.contains(NEXT), "{err}");
    err
}

fn passes_the_gate(model: &str, no_tools: Option<&str>) {
    let (ok, err) = bot(model, no_tools);
    assert!(!ok, "{err}");
    assert!(err.contains(NEXT), "{err}");
    assert!(!err.contains("起動しません"), "{err}");
}

#[test]
fn claude_with_the_tools_left_on_is_refused() {
    let err = refused(r#"["claude","-p"]"#, None);
    assert!(err.contains("切ってありません"), "{err}");
    assert!(err.contains("--tools"), "{err}");
}

#[test]
fn a_program_that_is_not_declared_is_refused_and_the_setting_is_named() {
    let err = refused(r#"["wrapper","-p"]"#, None);
    assert!(err.contains("判定できません"), "{err}");
    assert!(err.contains("KUREHA_MODEL_NO_TOOLS に wrapper"), "{err}");
}

#[test]
fn a_declared_program_passes_the_gate() {
    passes_the_gate(r#"["wrapper","-p"]"#, Some("other, wrapper"));
}

#[test]
fn a_declaration_must_match_the_first_word_as_written() {
    refused(r#"["/opt/x/wrapper","-p"]"#, Some("wrapper"));
}

#[test]
fn a_declaration_never_covers_claude() {
    let err = refused(r#"["claude","-p"]"#, Some("claude"));
    assert!(err.contains("claude には使えません"), "{err}");
}

#[test]
fn claude_with_an_unknown_flag_gets_no_declaration_advice() {
    let err = refused(
        r#"["claude","-p","--tools","","--strict-mcp-config","--bogus"]"#,
        Some("claude"),
    );
    assert!(err.contains("--bogus"), "{err}");
    assert!(!err.contains("KUREHA_MODEL_NO_TOOLS に"), "{err}");
}

#[test]
fn the_command_the_person_runs_passes_the_gate() {
    passes_the_gate(
        r#"["claude","-p","--model","m","--setting-sources","project","--tools","","--strict-mcp-config"]"#,
        None,
    );
}
