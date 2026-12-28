//! kureha#362: `kureha --version` says which release a file is, and that a file built any other way
//! is none. It opens no record and reads no setting.

use std::process::Command;

#[test]
fn a_build_that_is_no_release_says_so_and_leaves_nothing_behind() {
    let home = std::env::temp_dir().join(format!("kureha-362-version-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(&home).unwrap();
    // It prints one line and ends by itself.
    #[allow(clippy::disallowed_methods)]
    let out = Command::new(env!("CARGO_BIN_EXE_kureha"))
        .arg("--version")
        .current_dir(&home)
        .env_clear()
        .env("HOME", &home)
        .env("TMPDIR", &home)
        .output()
        .unwrap();
    let left: Vec<_> = std::fs::read_dir(&home)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    std::fs::remove_dir_all(&home).unwrap();
    let line = concat!(
        "kureha ",
        env!("CARGO_PKG_VERSION"),
        " (not a release build)\n"
    );
    assert_eq!(String::from_utf8(out.stdout).unwrap(), line);
    assert_eq!(String::from_utf8(out.stderr).unwrap(), "");
    assert!(out.status.success(), "{}", out.status);
    assert!(left.is_empty(), "it made {left:?}");
}
