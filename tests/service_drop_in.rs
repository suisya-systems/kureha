//! kureha#341: what systemd adds to the installed unit, or takes in its place, from any folder it
//! reads units from, so that `kureha doctor` calls no folder known by settings the service does not
//! get.

use kureha::service::{changed, changed_beside, unit_dirs};
use std::ffi::OsString;
use std::os::unix::fs::{MetadataExt, symlink};
use std::path::{Path, PathBuf};

fn write(path: &Path, content: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

const VARS: [(&str, &str); 6] = [
    ("HOME", "home"),
    ("XDG_CONFIG_HOME", "config"),
    ("XDG_RUNTIME_DIR", "run"),
    ("XDG_DATA_HOME", "data"),
    ("XDG_CONFIG_DIRS", "configs"),
    ("XDG_DATA_DIRS", "datas"),
];

/// A folder of the test's own, with the installed unit in it, and the user's systemd folders below
/// it. This machine's own are looked for by name alone.
fn case(name: &str) -> (PathBuf, PathBuf, Vec<PathBuf>, Vec<PathBuf>) {
    let root = std::env::temp_dir().join(format!("kureha-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("home")).unwrap();
    let unit = root.join("config/systemd/user/kureha.service");
    write(&unit, "[Service]\n");
    let get = |name: &str| -> Option<OsString> {
        let (_, dir) = VARS.iter().find(|(n, _)| *n == name)?;
        Some(root.join(dir).into())
    };
    let (ours, system) = unit_dirs(&get)
        .into_iter()
        .partition(|dir| dir.starts_with(&root));
    (root, unit, ours, system)
}

#[test]
fn the_folders_are_those_a_users_systemd_reads() {
    let (root, _, ours, system) = case("unit-dirs");
    // A file this process made is its user's.
    let uid = std::fs::metadata(root.join("home")).unwrap().uid();
    let _ = std::fs::remove_dir_all(&root);
    let user = PathBuf::from(format!("/run/user/{uid}/systemd/user"));
    assert!(unit_dirs(&|_| None).contains(&user), "with no HOME");
    let runtime = format!("/run/user/{uid}/systemd/user");
    for dir in [
        "/etc/systemd/user",
        "/run/systemd/user",
        "/usr/lib/systemd/user",
        &runtime,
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
    let other = |name: &str| (name == "SYSTEMD_UNIT_PATH").then(|| "/units".into());
    assert!(changed(Path::new("/none"), &other), "other folders");
}

#[test]
fn a_change_of_the_unit_is_seen_in_every_folder() {
    let (root, unit, ours, _) = case("drop-in");
    let mut wrong = Vec::new();
    let mut is = |want: bool, what: &str, path: &Path| {
        if changed_beside(&unit, &ours) != want {
            wrong.push(format!("{what}: {}", path.display()));
        }
    };
    is(false, "nothing", &root);
    for dir in &ours {
        let own = dir.join("kureha.service.d");
        std::fs::create_dir_all(&own).unwrap();
        is(true, "a drop-in", &own);
        std::fs::remove_dir(&own).unwrap();
        let other = dir.join("kureha.service");
        if other != unit {
            write(&other, "[Service]\n");
            is(true, "another unit", &other);
            std::fs::remove_file(&other).unwrap();
            symlink(&unit, &other).unwrap();
            is(false, "the same unit", &other);
            std::fs::remove_file(&other).unwrap();
        }
        // Another name for the unit, by its path, by the name alone, and through a further link.
        let alias = dir.join("alternate.service");
        for to in [unit.as_path(), Path::new("kureha.service")] {
            symlink(to, &alias).unwrap();
            is(true, "an alias", &alias);
            std::fs::remove_file(&alias).unwrap();
        }
        symlink(&unit, root.join("further")).unwrap();
        symlink(root.join("further"), &alias).unwrap();
        is(true, "an alias by a further link", &alias);
        std::fs::remove_file(&alias).unwrap();
        std::fs::remove_file(root.join("further")).unwrap();
        write(&root.join("unlike.service"), "[Service]\n");
        symlink(root.join("unlike.service"), &alias).unwrap();
        is(false, "a link to another unit", &alias);
        std::fs::remove_file(&alias).unwrap();
        let all = dir.join("service.d/10-x.conf");
        // What Fedora comes with: it changes no setting of kureha's.
        write(
            &all,
            "# a comment\n[Service]\n\nTimeoutStopFailureMode=abort\n",
        );
        is(false, "time limits", &all);
        for more in [
            "UnsetEnvironment=KUREHA_DB\n",
            "TimeoutStopSec=30\rUnsetEnvironment=KUREHA_DB\n",
            "TimeoutStopSec=30\0UnsetEnvironment=KUREHA_DB\n",
            "# a comment \\\nTimeoutStopSec=30\n",
            "TimeoutOfSomeLaterKind=1\n",
        ] {
            write(&all, &format!("[Service]\n{more}"));
            is(true, more, &all);
        }
        // A file that cannot be read tells nothing.
        std::fs::remove_file(&all).unwrap();
        symlink(root.join("none"), &all).unwrap();
        is(true, "unread", &all);
        std::fs::remove_dir_all(dir.join("service.d")).unwrap();
    }
    let _ = std::fs::remove_dir_all(&root);
    assert_eq!(wrong, Vec::<String>::new());
}
