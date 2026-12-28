//! kureha#362: `scripts/release-check.sh` starts a finished `kureha` file once, before it is
//! released. It passes the program built here, and refuses, with the name of the step, a file that
//! says it is another one or whose isolation of the model's child process does not hold.
//!
//! The files it must refuse are made up: each is the sound stand-in with one thing wrong.

mod common;

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, MutexGuard};

/// The line the stand-ins are to print for `--version`.
const VERSION: &str = "kureha 1.2.3";

/// One test at a time: on Linux a program just written cannot be started while a child that another
/// thread starts still has it open for writing.
fn alone() -> MutexGuard<'static, ()> {
    static ALONE: Mutex<()> = Mutex::new(());
    ALONE.lock().unwrap_or_else(|e| e.into_inner())
}

struct Folder(PathBuf);

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl Folder {
    fn new(name: &str) -> Folder {
        let root = std::env::temp_dir().join(format!("kureha-362-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("tmp")).unwrap();
        Folder(root)
    }

    /// Whether the script passes `kureha` as the file whose version line is `version`, and all it
    /// said. It must leave nothing in its temp folder either way.
    fn check(&self, kureha: &Path, version: &str) -> (bool, String) {
        let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/release-check.sh");
        let tmp = self.0.join("tmp");
        // Each program it starts here ends by itself.
        #[allow(clippy::disallowed_methods)]
        let out = Command::new("/bin/sh")
            .arg(script)
            .arg(kureha)
            .arg(version)
            .current_dir(&self.0)
            .env("TMPDIR", &tmp)
            .output()
            .unwrap();
        let said = String::from_utf8([out.stdout, out.stderr].concat()).unwrap();
        let left = std::fs::read_dir(&tmp).unwrap().count();
        assert_eq!(left, 0, "it left something behind: {said}");
        (out.status.success(), said)
    }
}

/// A made-up `kureha`: what it does for each thing the script asks of it, as shell commands. `cap`,
/// `isolation` and `no_model` say what the real one says.
#[derive(Clone, Copy)]
struct StandIn {
    version: &'static str,
    doctor: &'static str,
    /// `bot` on the normal path.
    normal: &'static str,
    /// The same with a temp folder that is not there.
    no_temp: &'static str,
    /// `bot` with a look-up program and no folder for it.
    no_folder: &'static str,
}

const SOUND: StandIn = StandIn {
    version: VERSION,
    doctor: "echo 'ok   KUREHA_MODEL: it is bounded'; echo 'FAIL makiba: not there'; exit 1",
    normal: "cap",
    no_temp: "isolation",
    no_folder: "no_model; cap",
};

impl StandIn {
    fn write(&self, folder: &Folder, name: &str) -> PathBuf {
        let StandIn {
            version,
            doctor,
            normal,
            no_temp,
            no_folder,
        } = self;
        let text = format!(
            r#"#!/bin/sh
cap() {{ echo 'kureha: KUREHA_MONEY_CAP_DAY is no amount' >&2; exit 1; }}
isolation() {{
    echo "kureha: モデルの子プロセスを隔離できませんでした：$TMPDIR/x。kureha bot を起動しません。" >&2
    exit 1
}}
no_model() {{ echo 'kureha bot: この起動ではモデルを動かしません：x' >&2; }}
case "$1" in
--version) echo '{version}' ;;
doctor) {doctor} ;;
bot)
    if [ ! -d "$TMPDIR" ]; then {no_temp}
    elif [ -n "${{KUREHA_DESK:-}}" ]; then {no_folder}
    else {normal}
    fi
    ;;
esac
"#
        );
        let path = folder.0.join(name);
        std::fs::write(&path, text).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }
}

#[test]
fn the_built_program_passes_the_release_check() {
    if !common::sandbox_gate("the_built_program_passes_the_release_check") {
        return;
    }
    let _alone = alone();
    let folder = Folder::new("built");
    let line = concat!(
        "kureha ",
        env!("CARGO_PKG_VERSION"),
        " (not a release build)"
    );
    let (passed, said) = folder.check(Path::new(env!("CARGO_BIN_EXE_kureha")), line);
    assert!(passed, "{said}");
}

#[test]
fn a_file_with_one_thing_wrong_is_refused_at_that_step() {
    let _alone = alone();
    let folder = Folder::new("stand-in");
    // The step that must refuse it, what is wrong, and the file.
    let wrong = [
        (
            "version",
            "it is another release",
            StandIn {
                version: "kureha 1.2.3 (not a release build)",
                ..SOUND
            },
        ),
        (
            "doctor",
            "the network bound fails, and a line with a longer name passes",
            StandIn {
                doctor: "echo 'FAIL KUREHA_MODEL: no bound'; echo 'ok   KUREHA_MODEL_ENV: read'",
                ..SOUND
            },
        ),
        (
            "bot",
            "the isolation fails",
            StandIn {
                normal: "isolation",
                ..SOUND
            },
        ),
        (
            "bot",
            "it runs without a model",
            StandIn {
                normal: "no_model; cap",
                ..SOUND
            },
        ),
        (
            "control 1",
            "it goes past the isolation on the normal path",
            StandIn {
                no_temp: "cap",
                ..SOUND
            },
        ),
        (
            "control 2",
            "it goes past the isolation on the path with no model",
            StandIn {
                no_folder: "cap",
                ..SOUND
            },
        ),
    ];
    let (passed, said) = folder.check(&SOUND.write(&folder, "sound"), VERSION);
    assert!(passed, "the sound stand-in is refused: {said}");
    let mut missed = Vec::new();
    for (at, (step, what, stand_in)) in wrong.iter().enumerate() {
        let file = stand_in.write(&folder, &format!("wrong-{at}"));
        let (passed, said) = folder.check(&file, VERSION);
        if passed || !said.contains(&format!("release-check: {step}: ")) {
            missed.push(format!("{step}, {what}: passed={passed}: {said}"));
        }
    }
    assert!(missed.is_empty(), "{missed:#?}");
}
