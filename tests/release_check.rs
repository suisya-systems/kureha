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

/// The line `kureha bot` says once the network bound held a throwaway child, without the hosts it
/// goes on to name (kureha#469).
const BOUND: &str =
    "kureha bot: モデルの子プロセスのネットワーク制限が、試しの子プロセスで効くことを確かめました";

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
        std::fs::create_dir_all(root.join("bin")).unwrap();
        let folder = Folder(root);
        // The script's `mktemp`, which writes down what it made.
        let log = folder.0.join("made");
        folder.executable(
            "bin/mktemp",
            &format!(
                "#!/bin/sh\nmade=$(PATH=/usr/bin:/bin mktemp \"$@\") || exit 1\n\
                 echo \"$made\" >>'{}'\necho \"$made\"\n",
                log.display()
            ),
        );
        folder
    }

    /// Writes a program of the given text at `name` in this folder.
    fn executable(&self, name: &str, text: &str) -> PathBuf {
        let path = self.0.join(name);
        std::fs::write(&path, text).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    /// Whether the script passes `kureha` as the file whose version line is `version`, and all it
    /// said. It must leave nothing behind either way: neither in its temp folder nor where it made
    /// its own folder, which on macOS is in /tmp.
    fn check(&self, kureha: &Path, version: &str) -> (bool, String) {
        let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/release-check.sh");
        let tmp = self.0.join("tmp");
        let log = self.0.join("made");
        let _ = std::fs::remove_file(&log);
        let mut path = self.0.join("bin").into_os_string();
        path.push(":");
        path.push(std::env::var_os("PATH").unwrap_or_default());
        // Each program it starts here ends by itself.
        #[allow(clippy::disallowed_methods)]
        let out = Command::new("/bin/sh")
            .arg(script)
            .arg(kureha)
            .arg(version)
            .current_dir(&self.0)
            .env("TMPDIR", &tmp)
            .env("PATH", path)
            .output()
            .unwrap();
        let said = String::from_utf8([out.stdout, out.stderr].concat()).unwrap();
        let left = std::fs::read_dir(&tmp).unwrap().count();
        assert_eq!(left, 0, "it left something behind: {said}");
        let made = std::fs::read_to_string(&log).unwrap_or_default();
        assert!(!made.is_empty(), "it made no folder with mktemp: {said}");
        for folder in made.lines() {
            assert!(!Path::new(folder).exists(), "it left {folder}: {said}");
        }
        (out.status.success(), said)
    }
}

/// A made-up `kureha`: what it does for each thing the script asks of it, as shell commands. `cap`,
/// `bound`, `isolation` and `no_model` say what the real one says.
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
    normal: "bound; cap",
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
bound() {{ echo '{BOUND}（つながるのは x だけ）。' >&2; }}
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
        folder.executable(name, &text)
    }
}

#[test]
fn the_built_program_passes_the_release_check() {
    if !common::sandbox_gate("the_built_program_passes_the_release_check") {
        return;
    }
    // On macOS the network bound needs no namespace, and `namespace_gate` would say not to run.
    if cfg!(target_os = "linux")
        && !common::namespace_gate("the_built_program_passes_the_release_check")
    {
        return;
    }
    let _alone = alone();
    let folder = Folder::new("built");
    let line = concat!(
        "kureha ",
        env!("CARGO_PKG_VERSION"),
        " (not a release build)"
    );
    let built = env!("CARGO_BIN_EXE_kureha");
    let (passed, said) = folder.check(Path::new(built), line);
    assert!(passed, "{said}");

    // The same once more through a program that keeps what the built one said at the normal start
    // of the bot: the one with a temp folder and no look-up program. That start itself must say
    // that the network bound held, before the cap ends it (kureha#469).
    let heard = folder.0.join("heard");
    let kept = folder.0.join("normal-start");
    let wrapper = folder.executable(
        "wrapper",
        &format!(
            r#"#!/bin/sh
'{built}' "$@" >'{heard}' 2>&1
status=$?
cat '{heard}'
if [ "$1" = bot ] && [ -d "$TMPDIR" ] && [ -z "${{KUREHA_DESK:-}}" ]; then cp '{heard}' '{kept}'; fi
exit $status
"#,
            heard = heard.display(),
            kept = kept.display(),
        ),
    );
    let (passed, said) = folder.check(&wrapper, line);
    assert!(passed, "{said}");
    let start = std::fs::read_to_string(&kept).unwrap();
    let lines: Vec<&str> = start.lines().collect();
    let (last, before) = lines.split_last().unwrap();
    assert!(last.contains("KUREHA_MONEY_CAP_DAY"), "{start}");
    assert!(before.iter().any(|l| l.starts_with(BOUND)), "{start}");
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
            "version",
            "it says one newline too many",
            StandIn {
                version: "kureha 1.2.3\n",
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
                normal: "bound; no_model; cap",
                ..SOUND
            },
        ),
        (
            "bot",
            "it does not say that the network bound held",
            StandIn {
                normal: "cap",
                ..SOUND
            },
        ),
        (
            "bot",
            "it says that the bound held only after the cap, on one line",
            StandIn {
                normal: "echo \"KUREHA_MONEY_CAP_DAY is no amount $(bound 2>&1)\" >&2; exit 1",
                ..SOUND
            },
        ),
        (
            "bot",
            "its last line, which names the cap, is the one that says the bound held",
            StandIn {
                normal: "echo \"$(bound 2>&1) KUREHA_MONEY_CAP_DAY\" >&2; exit 1",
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
