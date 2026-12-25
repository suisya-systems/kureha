//! kureha#341: what systemd adds to the installed unit from any folder it reads units from, so that
//! `kureha doctor` calls no folder known by settings the service does not get.

use kureha::service::{changed_beside, unit_dirs};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

fn write(path: &Path, content: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

#[test]
fn a_change_beside_the_unit_is_seen_in_every_folder_of_the_users_systemd() {
    let root = std::env::temp_dir().join(format!("kureha-drop-in-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let vars = [
        ("HOME", "home"),
        ("XDG_CONFIG_HOME", "config"),
        ("XDG_RUNTIME_DIR", "run"),
        ("XDG_DATA_HOME", "data"),
        ("XDG_CONFIG_DIRS", "configs"),
        ("XDG_DATA_DIRS", "datas"),
    ];
    let get = |name: &str| -> Option<OsString> {
        let (_, dir) = vars.iter().find(|(n, _)| *n == name)?;
        Some(root.join(dir).into())
    };
    let all = unit_dirs(&get);
    // This machine's own folders are looked for by name alone.
    let (ours, system): (Vec<PathBuf>, _) = all.into_iter().partition(|d| d.starts_with(&root));
    for dir in [
        "/etc/systemd/user",
        "/run/systemd/user",
        "/usr/lib/systemd/user",
    ] {
        assert!(system.contains(&dir.into()), "{dir}: {system:?}");
    }
    for dir in [
        "home/.config/systemd/user",
        "home/.local/share/systemd/user",
        "config/systemd/user",
        "config/systemd/user.control",
        "run/systemd/user",
        "run/systemd/user.control",
        "run/systemd/transient",
        "run/systemd/generator",
        "data/systemd/user",
        "configs/systemd/user",
        "datas/systemd/user",
    ] {
        assert!(ours.contains(&root.join(dir)), "{dir}: {ours:?}");
    }
    assert!(!changed_beside(&ours), "nothing is there");

    let mut wrong = Vec::new();
    for dir in &ours {
        let own = dir.join("kureha.service.d");
        std::fs::create_dir_all(&own).unwrap();
        if !changed_beside(&ours) {
            wrong.push(own.clone());
        }
        std::fs::remove_dir(&own).unwrap();
        let all = dir.join("service.d/10-x.conf");
        // What Fedora comes with: it changes no setting of kureha's.
        write(
            &all,
            "# a comment\n[Service]\n\nTimeoutStopFailureMode=abort\n",
        );
        if changed_beside(&ours) {
            wrong.push(all.clone());
        }
        write(&all, "[Service]\nUnsetEnvironment=KUREHA_DB\n");
        if !changed_beside(&ours) {
            wrong.push(all.clone());
        }
        std::fs::remove_dir_all(dir.join("service.d")).unwrap();
    }
    // A `service.d` that cannot be listed or read tells nothing.
    let link = ours[0].join("service.d/20-x.conf");
    std::fs::create_dir_all(link.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(root.join("none"), &link).unwrap();
    let unread = changed_beside(&ours);
    let _ = std::fs::remove_dir_all(&root);
    assert_eq!(wrong, Vec::<PathBuf>::new());
    assert!(unread, "a file that cannot be read");
}
