//! kureha#317: a model child cannot read the folder of the outside program that looks into
//! questions, whether a file was there when the bot started or was made later, nor any folder that
//! was ever given; and the bot does not start when the folder cannot be kept from it.
//!
//! The settings are read from the environment, so each start runs in a process of its own: this
//! program again, with a cleared environment and made-up files. There a real model child, under
//! the bot's own isolation, tries every path. A refusal counts only with the system's own words for
//! one, and beside a control: the same tries, outside the isolation, read the files.

mod common;

use kureha::bot::isolate::Isolation;
use kureha::bot::{ChildModel, Children, Model};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

/// Tells the second process what to try, as a JSON array of the arguments of `TRIES`.
const TRY: &str = "KUREHA_TEST_DESK_TRY";
/// Tells it which files to make once the isolation is built, as a JSON array.
const LATER: &str = "KUREHA_TEST_DESK_LATER";
const NOT_STARTED: &str = "<<not started>>";
const ANSWERED: &str = "<<answered>>";
/// The hang watchdog of a model child.
const WATCHDOG: Duration = Duration::from_secs(20);

const DIR: &str = "KUREHA_DESK_DIR";
const DESK: (&str, &str) = ("KUREHA_DESK", r#"["/bin/echo"]"#);

/// The system's words when the isolation refuses an open.
const REFUSED: &str = if cfg!(target_os = "macos") {
    "Operation not permitted"
} else {
    "Permission denied"
};

/// For each command and path it is given: tries it by the path, and by a link of its own. One
/// line a try: its number, its status, and what was read or said.
const TRIES: &str = r#"
export LC_ALL=C
n=0
t() {
  words=$("$2" "$3" 2>&1 </dev/null); status=$?
  printf '%s\t%s\t%s\n' "$1" "$status" "$(printf '%s' "$words" | /usr/bin/tr '\n' ' ')"
}
while [ $# -gt 0 ]; do
  t "$n" "$1" "$2"
  /bin/ln -s "$2" "link-$n"
  # `ls` shows a link itself, but for the slash.
  slash=; [ "$1" = /bin/cat ] || slash=/
  t "$n-by-link" "$1" "link-$n$slash"
  n=$((n + 1))
  shift 2
done
echo end
"#;

/// One case's files: a home, the record, the token, and `outer` for the folder and its neighbours.
struct Case {
    root: PathBuf,
}

impl Drop for Case {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn write(path: &Path, content: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, format!("{content}\n")).unwrap();
}

/// What came of a start: what the tries gave, or why the bot does not start.
type Started = Result<BTreeMap<String, (String, String)>, String>;

impl Case {
    fn new(name: &str) -> Case {
        let root = std::env::temp_dir().join(format!("kureha-desk-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for dir in ["home", "store", "outer"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        let root = root.canonicalize().unwrap();
        drop(kureha::store::open(&root.join("store/kureha.db")).unwrap());
        write(&root.join("token/discord"), "token");
        write(&root.join("outer/desk-notes/notes"), "content-plain");
        write(&root.join("outer/notes"), "content-plain");
        Case { root }
    }

    fn at(&self, path: &str) -> PathBuf {
        self.root.join(path)
    }

    /// The folder, with a file `key` in it and one deeper.
    fn desk(&self) -> PathBuf {
        let desk = self.at("outer/desk");
        write(&desk.join("key"), "content-secret");
        write(&desk.join("jobs/1"), "content-secret");
        desk
    }

    fn plain(&self) -> Vec<PathBuf> {
        ["outer/desk-notes/notes", "outer/notes"]
            .map(|p| self.at(p))
            .into()
    }

    /// One start of the bot's isolation with the settings `env`, the files `later` made after it,
    /// and `args` tried by a model child.
    // Every wait of the second process has a deadline of its own.
    #[allow(clippy::disallowed_methods)]
    fn start(&self, env: &[(&str, OsString)], later: &[PathBuf], args: &[String]) -> Started {
        let json = |of: &[String]| serde_json::to_string(of).unwrap();
        let later: Vec<String> = later.iter().map(|p| text(p)).collect();
        let out = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "in_a_process_of_its_own", "--nocapture"])
            .current_dir(&self.root)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", self.at("home"))
            .env("TMPDIR", std::env::temp_dir())
            .env("KUREHA_DB", self.at("store/kureha.db"))
            .env("KUREHA_DISCORD_TOKEN_FILE", self.at("token/discord"))
            .env(TRY, json(args))
            .env(LATER, json(&later))
            .envs(env.iter().map(|(k, v)| (*k, v)))
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&out.stdout).into_owned();
        if let Some((_, why)) = said.split_once(NOT_STARTED) {
            return Err(why.lines().next().unwrap().to_string());
        }
        let answer = said.split_once(ANSWERED).map(|(_, a)| a);
        let whole = answer.and_then(|a| a.split_once("\nend\n"));
        let (answer, _) = whole.unwrap_or_else(|| {
            let err = String::from_utf8_lossy(&out.stderr);
            panic!("the second process failed:\n{said}\n{err}")
        });
        Ok(read(answer))
    }

    /// A start that must work, whose child must be refused `secret` (files, or folders to list),
    /// by each path and by a link, and must read the plain files.
    fn refuses(&self, when: &str, env: &[(&str, OsString)], later: &[PathBuf], secret: &[PathBuf]) {
        let plain = self.plain();
        let mut args = Vec::new();
        for path in secret.iter().chain(&plain) {
            // The files made later are not there yet: they are no folders.
            let command = if path.is_dir() { "/bin/ls" } else { "/bin/cat" };
            args.extend([command.to_string(), text(path)]);
        }
        let inside = match self.start(env, later, &args) {
            Ok(inside) => inside,
            Err(why) => panic!("{when}: the bot did not start: {why}"),
        };
        let outside = self.control(&args);
        let mut wrong = Vec::new();
        for (i, path) in secret.iter().chain(&plain).enumerate() {
            for name in [i.to_string(), format!("{i}-by-link")] {
                let (status, words) = &outside[&name];
                assert_eq!(status, "0", "the control did not work: {path:?}: {words}");
                let (status, words) = &inside[&name];
                let right = if i < secret.len() {
                    status != "0" && words.contains(REFUSED)
                } else {
                    status == "0" && *words == outside[&name].1
                };
                if !right {
                    wrong.push(format!("{name} {}: {status} {words}", path.display()));
                }
            }
        }
        assert!(wrong.is_empty(), "{when}, wrong for the child: {wrong:#?}");
    }

    /// The tries outside the isolation.
    // Its commands end by themselves: they read files of a few bytes.
    #[allow(clippy::disallowed_methods)]
    fn control(&self, args: &[String]) -> BTreeMap<String, (String, String)> {
        let dir = self.at("control");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir(&dir).unwrap();
        let out = Command::new("/bin/sh")
            .args(["-c", TRIES, "sh"])
            .args(args)
            .current_dir(&dir)
            .output()
            .unwrap();
        let said = String::from_utf8(out.stdout).unwrap();
        read(said.strip_suffix("end\n").unwrap())
    }

    /// Why a start with `env` does not work.
    fn stops(&self, what: &str, env: &[(&str, OsString)]) -> String {
        match self.start(env, &[], &[]) {
            Err(why) => why,
            Ok(_) => panic!("{what}: the bot started"),
        }
    }

    /// The paths in the record, sorted.
    fn rows(&self) -> Result<Vec<PathBuf>, String> {
        let conn = kureha::store::open(&self.at("store/kureha.db")).unwrap();
        let mut rows = conn
            .prepare("SELECT path FROM desk_folder ORDER BY path")
            .map_err(|e| e.to_string())?;
        let rows = rows.query_map([], |r| r.get::<_, String>(0)).unwrap();
        Ok(rows.map(|r| PathBuf::from(r.unwrap())).collect())
    }
}

fn text(path: &Path) -> String {
    path.to_str().unwrap().to_string()
}

fn set(folder: &Path) -> Vec<(&'static str, OsString)> {
    vec![(DESK.0, DESK.1.into()), (DIR, folder.into())]
}

fn read(answer: &str) -> BTreeMap<String, (String, String)> {
    let mut out = BTreeMap::new();
    for line in answer.lines().filter(|l| !l.is_empty()) {
        let mut parts = line.splitn(3, '\t').map(String::from);
        let (name, status, words) = (parts.next(), parts.next(), parts.next());
        let told = (status.expect(answer), words.expect(answer));
        assert!(out.insert(name.unwrap(), told).is_none(), "{answer}");
    }
    out
}

/// Not a test of its own: the second process of the others, which say what to try.
#[tokio::test]
async fn in_a_process_of_its_own() {
    let Ok(args) = std::env::var(TRY) else {
        return;
    };
    let isolation = match Isolation::for_bot() {
        Ok(isolation) => isolation,
        Err(e) => {
            println!("{NOT_STARTED}{e}");
            return;
        }
    };
    let later: Vec<PathBuf> = serde_json::from_str(&std::env::var(LATER).unwrap()).unwrap();
    for path in &later {
        write(path, "content-secret");
    }
    let mut argv: Vec<String> = ["/bin/sh", "-c", TRIES, "sh"].map(String::from).into();
    argv.extend(serde_json::from_str::<Vec<String>>(&args).unwrap());
    let answer = ChildModel::isolated(argv, isolation)
        .ask_within(&Arc::new(Children::new()), String::new(), WATCHDOG)
        .await
        .unwrap();
    println!("{ANSWERED}\n{answer}\n");
}

#[test]
fn a_child_cannot_read_the_folder_now_later_or_once_the_settings_are_gone() {
    if !common::sandbox_gate(
        "a_child_cannot_read_the_folder_now_later_or_once_the_settings_are_gone",
    ) {
        return;
    }
    let case = Case::new("whole");
    let desk = case.desk();
    let later = [desk.join("late"), desk.join("late-jobs/2")];
    let there = [desk.clone(), desk.join("key"), desk.join("jobs/1")];
    let all = [&there[..], &later[..]].concat();
    case.refuses("with the settings", &set(&desk), &later, &all);
    let later = [desk.join("later-still")];
    let all = [&all[..], &later[..]].concat();
    case.refuses("with neither setting", &[], &later, &all);
}

#[test]
fn a_folder_reached_by_a_link_is_refused_where_it_led_and_where_it_leads() {
    if !common::sandbox_gate(
        "a_folder_reached_by_a_link_is_refused_where_it_led_and_where_it_leads",
    ) {
        return;
    }
    let case = Case::new("link");
    let [a, b, link] = ["outer/a", "outer/b", "outer/link"].map(|p| case.at(p));
    for folder in [&a, &b] {
        write(&folder.join("key"), "content-secret");
    }
    symlink(&a, &link).unwrap();
    let to_a = [a.join("key"), link.join("key"), a.clone()];
    case.refuses("led to a", &set(&link), &[], &to_a);
    std::fs::remove_file(&link).unwrap();
    symlink(&b, &link).unwrap();
    let both = [a.join("key"), b.join("key"), link.join("key"), b.clone()];
    case.refuses("turned to b", &set(&link), &[], &both);
    case.refuses("with neither setting", &[], &[], &both);
}

#[test]
fn a_folder_made_after_the_start_is_refused() {
    if !common::sandbox_gate("a_folder_made_after_the_start_is_refused") {
        return;
    }
    let case = Case::new("made-later");
    let desk = case.at("outer/desk");
    let only_dir = [(DIR, desk.clone().into())];
    let key = desk.join("key");
    let made = std::slice::from_ref(&key);
    case.refuses("made after the start", &only_dir, made, made);

    // Where the volume ignores letter case, made under another case.
    std::fs::write(case.at("outer/CASE"), "").unwrap();
    if case.at("outer/case").exists() {
        let case = Case::new("made-later-case");
        let given = case.at("outer/desk");
        let made = case.at("outer/Desk/key");
        let tries = [made.clone(), given.join("key")];
        case.refuses("in another case", &[(DIR, given.into())], &[made], &tries);
    }
}

#[test]
fn a_folder_is_written_once_and_two_names_in_it_do_not_stop_the_start() {
    if !common::sandbox_gate("a_folder_is_written_once_and_two_names_in_it_do_not_stop_the_start") {
        return;
    }
    let case = Case::new("rows");
    let desk = case.desk();
    std::fs::hard_link(desk.join("key"), desk.join("jobs/second")).unwrap();
    let link = case.at("outer/link");
    symlink(&desk, &link).unwrap();
    let key = [desk.join("key"), desk.join("jobs/second")];
    for start in ["first", "second", "third"] {
        case.refuses(start, &set(&link), &[], &key);
    }
    assert_eq!(case.rows(), Ok(vec![desk, link]));
}

#[test]
fn the_bot_does_not_start_without_a_folder_it_can_protect() {
    let case = Case::new("stops");
    let mut wrong = Vec::new();
    let mut said = |what: &str, env: &[(&str, OsString)], words: &str| {
        let why = case.stops(what, env);
        if !why.contains(words) {
            wrong.push(format!("{what}: {why}"));
        }
    };
    let desk = [(DESK.0, OsString::from(DESK.1))];
    said("no folder", &desk, "KUREHA_DESK_DIR がありません");
    let none = case.at("outer/none");
    said("not there", &set(&none), "フォルダがありません");
    // It opens nothing, wherever its parts would lead.
    let missing = case.at("outer/none/../desk-notes");
    said("a missing part", &set(&missing), "フォルダがありません");
    let file = case.at("outer/notes");
    said("a file", &set(&file), "フォルダがありません");
    let relative = Path::new("outer/desk-notes");
    let not_a_path = "KUREHA_DESK_DIR をフォルダのパスとして使えません";
    said("relative", &set(relative), not_a_path);
    said("relative alone", &[(DIR, relative.into())], not_a_path);
    said("a line break", &set(Path::new("/a\nb")), not_a_path);
    let store = case.at("store");
    said("the record", &set(&store), "kureha のデータベース を含む");
    said("the home", &set(&case.at("home")), "ホームフォルダ を含む");
    said("everything", &set(Path::new("/")), "ルート（/） を含む");
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn a_start_with_the_setting_put_right_works_after_one_that_was_refused() {
    if !common::sandbox_gate("a_start_with_the_setting_put_right_works_after_one_that_was_refused")
    {
        return;
    }
    let case = Case::new("put-right");
    let desk = case.desk();
    for refused in [case.at("home"), case.at("outer/none")] {
        let why = case.stops("refused", &set(&refused));
        assert!(why.contains("KUREHA_DESK_DIR"), "{why}");
    }
    case.refuses("put right", &set(&desk), &[], &[desk.join("key")]);
}

#[test]
fn a_name_outside_the_folder_stops_the_start_also_with_the_settings_gone() {
    let case = Case::new("hard-link");
    let (desk, link) = (case.desk(), case.at("outer/link"));
    std::fs::hard_link(desk.join("jobs/1"), case.at("outer/outside")).unwrap();
    symlink(&desk, &link).unwrap();
    // The link's row and the folder's own: the file is still met under one name.
    for env in [set(&link), set(&desk), vec![]] {
        let why = case.stops("a hard link outside", &env);
        assert!(why.contains("ハードリンク"), "{env:?}: {why}");
    }
}

#[test]
fn a_folder_whose_name_outside_is_gone_stays_refused_without_the_settings() {
    if !common::sandbox_gate(
        "a_folder_whose_name_outside_is_gone_stays_refused_without_the_settings",
    ) {
        return;
    }
    let case = Case::new("hard-link-gone");
    let desk = case.desk();
    let outside = case.at("outer/outside");
    std::fs::hard_link(desk.join("jobs/1"), &outside).unwrap();
    let why = case.stops("a hard link outside", &set(&desk));
    assert!(why.contains("ハードリンク"), "{why}");
    std::fs::remove_file(&outside).unwrap();
    case.refuses("the link is gone", &[], &[], &[desk.join("jobs/1")]);
}

#[test]
fn a_folder_that_cannot_be_listed_stops_the_start() {
    let case = Case::new("shut");
    let desk = case.desk();
    let jobs = desk.join("jobs");
    let mode = |m| std::fs::set_permissions(&jobs, std::fs::Permissions::from_mode(m)).unwrap();
    mode(0o000);
    let shut = std::fs::read_dir(&jobs).is_err();
    let why = case.start(&set(&desk), &[], &[]);
    mode(0o700);
    assert!(shut, "this user (root?) lists every folder");
    let why = why.expect_err("the bot started");
    assert!(why.contains("中を確かめられません"), "{why}");
}

#[test]
fn a_folder_whose_name_no_rule_can_hold_is_refused_and_not_written() {
    let mut wrong = Vec::new();
    let case = Case::new("names");
    // Composed and decomposed, and a mark no pattern can hold.
    for (name, there) in [
        ("デスク", true),
        ("テ\u{3099}スク", false),
        ("調べもの", false),
        ("de[sk", true),
        ("de]sk", false),
    ] {
        let desk = case.at("outer").join(name);
        if there {
            std::fs::create_dir(&desk).unwrap();
        }
        let why = case.stops(name, &[(DIR, desk.into())]);
        if !why.contains("確かに守れない文字") {
            wrong.push(format!("{name}: {why}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
    assert_eq!(case.rows(), Ok(vec![]));
}

#[test]
fn a_folder_that_holds_the_models_command_is_refused_and_not_written() {
    let case = Case::new("command");
    let program = |at: &str| {
        write(&case.at(at), "#!/bin/sh");
        let mode = std::fs::Permissions::from_mode(0o755);
        std::fs::set_permissions(case.at(at), mode).unwrap();
    };
    program("outer/desk/model");
    program("tools/desk/other");
    std::fs::create_dir_all(case.at("bin")).unwrap();
    symlink(case.at("outer/desk/model"), case.at("bin/linked")).unwrap();
    // On macOS a name outside ASCII above the folder is refused as any name.
    let wide = case.at("調査/desk");
    std::fs::create_dir_all(&wide).unwrap();
    let desk = case.at("outer/desk");
    let mut wrong = Vec::new();
    for (what, folder, path, command) in [
        ("by its path", &desk, "", text(&desk.join("model"))),
        ("on PATH", &desk, "outer/desk", "model".into()),
        ("by a link on PATH", &desk, "bin", "linked".into()),
        ("under any name", &wide, "tools/desk", "other".into()),
    ] {
        let mut env = set(folder);
        env.push(("KUREHA_MODEL", format!("[{command:?}]").into()));
        let path = format!("{}:/usr/bin:/bin", case.at(path).display());
        env.push(("PATH", path.into()));
        let why = case.stops(what, &env);
        if !why.contains("モデルのコマンド を含む") {
            wrong.push(format!("{what}: {why}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
    assert_eq!(case.rows(), Ok(vec![]));
}

/// The lines of `kureha doctor` in a shell with `env`, `file` being the service's settings.
// The built program: each wait of its own has a deadline.
#[allow(clippy::disallowed_methods)]
fn doctor(case: &Case, env: &[(&str, OsString)], file: Option<&str>) -> Vec<String> {
    let settings = case.at("home/.config/kureha/env");
    if let Some(file) = file {
        write(&settings, file);
        let mode = std::fs::Permissions::from_mode(0o600);
        std::fs::set_permissions(&settings, mode).unwrap();
    }
    let out = Command::new(env!("CARGO_BIN_EXE_kureha"))
        .arg("doctor")
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", case.at("home"))
        .env("KUREHA_DB", case.at("store/kureha.db"))
        .envs(env.iter().map(|(k, v)| (*k, v)))
        .output()
        .unwrap();
    let said = String::from_utf8(out.stdout).unwrap();
    said.lines().map(String::from).collect()
}

fn line(lines: &[String], what: &str) -> Option<String> {
    let what = format!("{what}:");
    let named = |l: &&String| l.split_whitespace().nth(1) == Some(&what);
    lines.iter().find(named).cloned()
}

#[test]
fn doctor_says_what_the_folders_setting_lacks() {
    let case = Case::new("doctor");
    let desk = case.desk();
    assert_eq!(line(&doctor(&case, &[], None), DIR), None);
    let shell = |env: &[(&str, OsString)]| line(&doctor(&case, env, None), DIR).unwrap_or_default();
    let alone = [(DESK.0, OsString::from(DESK.1))];
    let said = shell(&alone);
    // On macOS there is always a `service` line, which then decides what is lacking.
    let kind = if cfg!(target_os = "macos") {
        "WARN"
    } else {
        "FAIL"
    };
    assert!(
        said.starts_with(kind) && said.contains("KUREHA_DESK_DIR がありません"),
        "{said}"
    );
    let said = shell(&set(&case.at("home")));
    assert!(
        said.starts_with("FAIL") && said.contains("ホームフォルダ"),
        "{said}"
    );
    let said = shell(&set(&desk));
    assert!(said.starts_with("ok "), "{said}");
    let said = shell(&[(DIR, case.at("outer/none").into())]);
    assert!(
        said.starts_with("WARN") && said.contains("まだありません"),
        "{said}"
    );

    // The service's settings: the command without the folder, then both, the shell lacking one.
    let file = format!("{}={}", DESK.0, r#"["/opt/secret-name"]"#);
    let said = line(&doctor(&case, &[], Some(&file)), "service").unwrap();
    assert!(said.starts_with("FAIL") && said.contains(DIR), "{said}");
    if !cfg!(target_os = "macos") {
        assert!(!said.contains("secret-name"), "{said}");
    }
    let none = case.at("outer/secret-name");
    let not_there = format!("{file}\n{DIR}={}", none.display());
    let said = line(&doctor(&case, &[], Some(&not_there)), "service").unwrap();
    assert!(said.contains(DIR), "{said}");
    assert!(said.contains("調べもの係のフォルダ"), "{said}");
    if !cfg!(target_os = "macos") {
        assert!(!said.contains("secret-name"), "{said}");
    }
    let both = format!("{file}\n{DIR}={}", desk.display());
    let lines = doctor(&case, &alone, Some(&both));
    let said = line(&lines, "service").unwrap();
    assert!(!said.contains("調べもの係のフォルダ"), "{said}");
    let said = line(&lines, DIR).unwrap_or_default();
    assert!(
        said.starts_with("WARN") && said.contains("このシェル"),
        "{said}"
    );
}

/// kureha#350: a start of the built `kureha bot` that writes `folder` into the record, and stops
/// since no model is set.
// The built program stops by itself.
#[allow(clippy::disallowed_methods)]
fn record_folder(case: &Case, folder: &Path) {
    let out = Command::new(env!("CARGO_BIN_EXE_kureha"))
        .arg("bot")
        .current_dir(&case.root)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", case.at("home"))
        .env("TMPDIR", std::env::temp_dir())
        .env("KUREHA_DB", case.at("store/kureha.db"))
        .env(DIR, folder)
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "the bot started: {said}");
    assert!(
        case.rows().unwrap().contains(&folder.to_path_buf()),
        "{said}"
    );
}

/// The `desk folder` lines of `kureha doctor`, with `settings` in the file of the installed
/// service and a shell that names no folder.
fn desk_folder_lines(case: &Case, settings: &str) -> Vec<String> {
    let env_file = case.at("home/.config/kureha/env");
    let exe = Path::new(env!("CARGO_BIN_EXE_kureha"));
    let (unit, definition) = if cfg!(target_os = "macos") {
        (
            "home/Library/LaunchAgents/io.github.suisya-systems.kureha.plist",
            kureha::launchd::plist_text(exe, &env_file).unwrap(),
        )
    } else {
        (
            "home/.config/systemd/user/kureha.service",
            kureha::service::unit_text(&exe.canonicalize().unwrap(), &env_file),
        )
    };
    let unit = case.at(unit);
    std::fs::create_dir_all(unit.parent().unwrap()).unwrap();
    std::fs::write(unit, definition).unwrap();
    let lines = doctor(case, &[], Some(settings));
    let desk = lines.into_iter().filter(|l| l.contains(" desk folder: "));
    desk.collect()
}

#[test]
fn doctor_warns_when_a_path_is_not_read_as_it_is_written() {
    let case = Case::new("written");
    let [desk, tabbed, plain, slashed] =
        ["outer/desk", "outer/desk\t", "outer/ab", "outer/a\\b"].map(|p| case.at(p));
    for folder in [&desk, &tabbed, &plain, &slashed] {
        std::fs::create_dir_all(folder).unwrap();
    }
    // What the service reads is known to the record; what was typed is not.
    record_folder(&case, &desk);
    record_folder(&case, &plain);
    let db = text(&case.at("store/kureha.db"));
    let (desk, tabbed, slashed) = (text(&desk), text(&tabbed), text(&slashed));
    let mut wrong = Vec::new();
    for (name, folder_line, db_line) in [
        (DIR, tabbed.clone(), db.clone()),
        (DIR, slashed, db.clone()),
        // Read as written, and it holds a control character.
        (DIR, format!("\"{tabbed}\""), db.clone()),
        ("KUREHA_DB", desk, format!("{db}\t")),
    ] {
        let settings = format!("{DIR}={folder_line}\nKUREHA_DB={db_line}");
        let lines = desk_folder_lines(&case, &settings);
        let words = format!("サービスの設定ファイルの {name} の行は");
        let right = matches!(&lines[..], [line] if line.starts_with("WARN")
            && line.contains(&words)
            && !line.contains(&text(&case.root))
            && !line.contains("outer"));
        if !right {
            wrong.push((settings, lines));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn doctor_stays_ok_for_a_line_read_as_written() {
    let case = Case::new("as-written");
    let desk = case.desk();
    record_folder(&case, &desk);
    let (desk, db) = (text(&desk), text(&case.at("store/kureha.db")));
    for settings in [
        format!("{DIR}={desk}\nKUREHA_DB={db}"),
        format!("{DIR}=\"{desk}\"\nKUREHA_DB='{db}'"),
        format!("{DIR}={desk}\r\nKUREHA_DB={db}\r"),
    ] {
        let lines = desk_folder_lines(&case, &settings);
        assert!(
            matches!(&lines[..], [line] if line.starts_with("ok ")),
            "{settings:?}: {lines:?}"
        );
    }
}
