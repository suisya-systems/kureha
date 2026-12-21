//! kureha#181: conversations said before the handovers were recorded have no `handover` rows;
//! `kureha forget --before` then says "none" only of the record, and that earlier handovers are
//! not listed, never that nothing was ever handed to a provider.

use kureha::store;

// `kureha forget` only reads and writes the DB and exits at once, so waiting for it is bounded.
#[allow(clippy::disallowed_methods)]
#[test]
fn utterances_from_before_the_record_are_forgotten_with_a_qualified_none() {
    let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("forget-upgrade-181");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("kureha.db");
    {
        let c = store::open(&path).unwrap();
        c.execute(
            "INSERT INTO utterance (at, who, body, stopped) VALUES ('2026-12-01T10:00:00Z', 'person', 'old', 0)",
            [],
        )
        .unwrap();
    }
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_kureha"))
        .env("KUREHA_DB", &path)
        .args(["forget", "--before", "2026-12-02T00:00:00Z"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains("forgot 1 utterance(s)"), "{text}");
    assert!(text.contains("記録のうえでは"), "{text}");
    assert!(text.contains("これより前"), "{text}");
    // Never the bare claim, only the one qualified by the record.
    assert!(
        text.lines()
            .all(|l| !l.starts_with("この内容は、モデル提供元には渡していません。")),
        "{text}"
    );
}
