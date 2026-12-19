//! kureha#37: `kureha service install` writes a systemd user unit that runs this executable's
//! `bot` and reads the settings file; `uninstall` removes it; a host without systemd is refused.

use kureha::service;
use std::path::{Path, PathBuf};

fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("kureha-service-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn unit_names_this_executable_and_the_settings_file() {
    let exe = Path::new("/opt/kureha/bin/kureha");
    let env = Path::new("/home/p/.config/kureha/env");
    let text = service::unit_text(exe, env);
    assert!(
        text.lines()
            .any(|l| l == "ExecStart=/opt/kureha/bin/kureha bot"),
        "{text}"
    );
    assert!(text.lines().any(|l| l == "Restart=on-failure"), "{text}");
    assert!(
        text.lines()
            .any(|l| l == "EnvironmentFile=/home/p/.config/kureha/env"),
        "{text}"
    );
    assert!(
        text.lines().any(|l| l == "WantedBy=default.target"),
        "{text}"
    );
}

#[test]
fn a_path_with_a_space_is_quoted() {
    let text = service::unit_text(
        Path::new("/opt/my kureha/kureha"),
        Path::new("/c/kureha/env"),
    );
    assert!(
        text.lines()
            .any(|l| l == "ExecStart=\"/opt/my kureha/kureha\" bot"),
        "{text}"
    );
}

#[test]
fn the_settings_file_is_under_the_config_home() {
    assert_eq!(
        service::env_file_in(Some("/x/cfg".into()), Some("/h".into())).unwrap(),
        PathBuf::from("/x/cfg/kureha/env")
    );
    assert_eq!(
        service::env_file_in(None, Some("/h".into())).unwrap(),
        PathBuf::from("/h/.config/kureha/env")
    );
    assert_eq!(
        service::unit_file_in(Some("/x/cfg".into()), Some("/h".into())).unwrap(),
        PathBuf::from("/x/cfg/systemd/user/kureha.service")
    );
    assert!(service::env_file_in(None, None).is_err());
}

#[test]
fn install_writes_the_unit_prints_the_two_lines_and_uninstall_removes_it() {
    let d = tmp("roundtrip");
    let run = d.join("run");
    std::fs::create_dir_all(run.join("system")).unwrap();
    let unit = d.join("cfg/systemd/user/kureha.service");
    let exe = Path::new("/opt/kureha");
    let env = d.join("cfg/kureha/env");

    let said = service::install(&run, &unit, exe, &env).unwrap();
    assert!(said.contains("systemctl --user daemon-reload"), "{said}");
    assert!(
        said.contains("systemctl --user enable --now kureha.service"),
        "{said}"
    );
    assert_eq!(
        std::fs::read_to_string(&unit).unwrap(),
        service::unit_text(exe, &env)
    );

    service::uninstall(&unit).unwrap();
    assert!(!unit.exists());
    // A second uninstall says nothing is there, and is not a failure.
    assert!(service::uninstall(&unit).is_ok());
}

#[test]
fn without_systemd_install_says_so_and_writes_nothing() {
    let d = tmp("nosystemd");
    let unit = d.join("cfg/systemd/user/kureha.service");
    let err = service::install(
        &d.join("run"),
        &unit,
        Path::new("/opt/kureha"),
        &d.join("env"),
    )
    .unwrap_err()
    .to_string();
    assert!(err.contains("systemd"), "{err}");
    assert!(!unit.exists());
}
