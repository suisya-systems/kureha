//! kureha#341: the two signs the person waits for before a key goes in (`README.md`, "The outside
//! program's folder") speak of the folder they mean and of the kureha that runs now.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const DIR: &str = "KUREHA_DESK_DIR";
const DB: &str = "KUREHA_DB";
const KNOWN: &str = "調べもの係のフォルダは、この kureha の記録にあります（照合番号 ";

struct Case(PathBuf);

impl Drop for Case {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn write(path: &Path, content: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

impl Case {
    fn new(name: &str) -> Case {
        let root = std::env::temp_dir().join(format!("kureha-signs-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for dir in ["home", "old", "new"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        Case(root.canonicalize().unwrap())
    }

    fn at(&self, path: &str) -> String {
        self.0.join(path).to_str().unwrap().to_string()
    }

    fn command(&self, what: &str, env: &[(&str, &str)]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_kureha"));
        command
            .arg(what)
            .current_dir(&self.0)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", self.at("home"))
            .env("TMPDIR", std::env::temp_dir())
            .env("TZ", "UTC")
            .envs(env.iter().copied());
        command
    }

    /// A start that stops by itself, since no model is set: its process number and what it said.
    // The built program stops by itself.
    #[allow(clippy::disallowed_methods)]
    fn start(&self, env: &[(&str, &str)]) -> (u32, String) {
        let mut command = self.command("bot", env);
        let child = command
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let id = child.id();
        let out = child.wait_with_output().unwrap();
        let said = String::from_utf8(out.stderr).unwrap();
        assert!(!out.status.success(), "the bot started: {said}");
        (id, said)
    }

    /// The `desk folder` lines of `kureha doctor`, with `settings` in the file of the installed
    /// service and a shell that names no folder.
    // The built program: each wait of its own has a deadline.
    #[allow(clippy::disallowed_methods)]
    fn doctor(&self, settings: &str) -> Vec<String> {
        let env_file = self.0.join("home/.config/kureha/env");
        write(&env_file, settings);
        let exe = Path::new(env!("CARGO_BIN_EXE_kureha"));
        let (unit, text) = match cfg!(target_os = "macos") {
            true => (
                "home/Library/LaunchAgents/io.github.suisya-systems.kureha.plist",
                kureha::launchd::plist_text(exe, &env_file).unwrap(),
            ),
            false => (
                "home/.config/systemd/user/kureha.service",
                kureha::service::unit_text(&exe.canonicalize().unwrap(), &env_file),
            ),
        };
        write(&self.0.join(unit), &text);
        let out = self.command("doctor", &[]).output().unwrap();
        let said = String::from_utf8(out.stdout).unwrap();
        let lines = said.lines().filter(|l| l.contains(" desk folder: "));
        lines.map(String::from).collect()
    }
}

#[test]
fn doctor_warns_when_the_settings_file_gives_the_folder_or_the_record_twice() {
    let case = Case::new("twice");
    let (old, new, db) = (case.at("old"), case.at("new"), case.at("store/kureha.db"));
    case.start(&[(DIR, &old), (DB, &db)]);
    let one = format!("{DIR}={old}\n{DB}={db}\n");
    let mut wrong = Vec::new();
    let mut is = |kind: &str, settings: String| {
        let lines = case.doctor(&settings);
        let right =
            matches!(&lines[..], [line] if line.starts_with(kind) && line.contains("サービス"));
        if !right || (kind == "WARN" && !lines[0].contains("2 行以上")) {
            wrong.push((settings, lines));
        }
    };
    is("ok ", one.clone());
    is("ok ", format!("# {DIR}={new}\n; {DIR}={new}\n{one}"));
    // The new folder above the old line: the service takes the last.
    is("WARN", format!("{DIR}={new}\n{one}"));
    is("WARN", format!(" \t{DIR} = \"{new}\"\r\n{one}"));
    is("WARN", format!("{DIR}='{old}'\n{one}"));
    is("WARN", format!("{DIR}=\n{one}"));
    is("WARN", format!("{DB}={new}/other.db\n{one}"));
    // Systemd passes over this line, and kureha refuses the file: no sign either way.
    let exported = case.doctor(&format!("export {DIR}={new}\n{one}"));
    assert_eq!(wrong, vec![], "{one}");
    assert_eq!(exported, Vec::<String>::new());
}

#[test]
fn the_line_of_a_start_says_which_start_it_is_of() {
    let case = Case::new("start");
    let (desk, db) = (case.at("old"), case.at("a/kureha.db"));
    let other = case.at("b/kureha.db");
    let line = || {
        let from = jiff::Timestamp::now().as_second();
        let (id, said) = case.start(&[(DIR, &desk), (DB, &db)]);
        let to = jiff::Timestamp::now().as_second();
        let line = said.lines().find(|l| l.contains(KNOWN)).expect(&said);
        let (_, rest) = line.split_once("この行は ").expect(line);
        let (at, rest) = rest.split_once(" に起動した").expect(line);
        assert_eq!(rest, format!("プロセス {id} のものです。"), "{line}");
        let at = jiff::civil::DateTime::strptime("%Y-%m-%d %H:%M:%S", at).expect(line);
        let at = jiff::tz::TimeZone::UTC.to_timestamp(at).unwrap();
        let at = at.as_second();
        assert!(from <= at && at <= to, "{from} {to}: {line}");
        line.to_string()
    };
    assert_ne!(line(), line());
    // A later start on another record without the folder says nothing: what is left in the log is
    // the line of a process that is gone.
    let (_, said) = case.start(&[(DB, &other)]);
    assert!(!said.contains("調べもの係"), "{said}");
}
