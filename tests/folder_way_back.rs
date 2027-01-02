//! kureha#342: a folder that holds the model's command is refused also while the command is missing,
//! and never written down; and a folder written down by mistake is taken out of the record by the
//! person's own command, `kureha folders`, in two steps, and by nothing else.
//!
//! Each start is the built program with a cleared environment, made-up files and a wrong person's id,
//! so it stops before Discord. Whether a start has a model, and what its child may read, is then seen
//! with a real one under the bot's own isolation, in a process of its own, as in `desk_folder.rs`.

mod common;

use jiff::Timestamp;
use kureha::bot::isolate::Isolation;
use kureha::bot::{ChildModel, Children, ForBot, Model};
use kureha::store;
use rusqlite::{Connection, OpenFlags, params};
use std::ffi::OsString;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

/// Tells the second process which files its child is to read, as a JSON array.
const TRY: &str = "KUREHA_TEST_WAY_BACK_TRY";
const CAME: &str = "<<came>>";
/// The hang watchdog of a model child.
const WATCHDOG: Duration = Duration::from_secs(20);

const DESK: &str = "KUREHA_DESK_DIR";
const MAIL: &str = "KUREHA_MAIL_DIR";
const CALENDAR: &str = "KUREHA_CALENDAR";
const DB: &str = "KUREHA_DB";

/// The model's command, by a name no system has.
const TOOL: &str = "way-back-model";

const PLACE: &str = "モデルのコマンドが入るはずの場所（PATH のフォルダ）";
const NOTHING_YET: &str = "まだ何も変えていません";
const CHANGED: &str = "前に見せたときと、フォルダの中身か記録が変わっています。";
const OPENED: &str = "を記録から外しました";
const OWN: &str = "（本人だけが読めるファイル。鍵のことがあります）";

/// Reads each file it is given: one line a file.
const TRIES: &str = r#"
for f in "$@"; do
  if /bin/cat "$f" >/dev/null 2>&1 </dev/null; then echo read; else echo refused; fi
done
"#;

type Env = Vec<(&'static str, OsString)>;

fn set(name: &'static str, value: impl Into<OsString>) -> Env {
    vec![(name, value.into())]
}

fn text(path: &Path) -> &str {
    path.to_str().unwrap()
}

fn mode(path: &Path, mode: u32) {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

fn write(path: &Path, content: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, format!("{content}\n")).unwrap();
    mode(path, 0o644);
}

/// What the built program said, and whether it ended well.
struct Said {
    ok: bool,
    out: String,
    err: String,
}

impl Said {
    fn all(&self) -> String {
        format!("{}{}", self.out, self.err)
    }

    /// The code of the command that the first step ends with.
    #[track_caller]
    fn code(&self) -> String {
        let told = self.out.split_once(" --code ");
        let (_, code) = told.unwrap_or_else(|| panic!("no code: {}", self.all()));
        code.trim().to_string()
    }
}

struct Case {
    root: PathBuf,
}

impl Drop for Case {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

impl Case {
    fn new(name: &str) -> Case {
        let root = std::env::temp_dir().join(format!("kureha-342-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for dir in ["home", "outer", "store", "temp", "empty"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        let root = root.canonicalize().unwrap();
        write(&root.join("token/discord"), "token");
        mode(&root.join("token/discord"), 0o600);
        Case { root }
    }

    fn at(&self, path: &str) -> PathBuf {
        self.root.join(path)
    }

    fn db(&self) -> PathBuf {
        self.at("store/kureha.db")
    }

    /// A folder in `outer` with a file `notes` in it.
    fn folder(&self, name: &str) -> PathBuf {
        let folder = self.at("outer").join(name);
        write(&folder.join("notes"), "content-plain");
        folder
    }

    /// Puts the model's command at `dir`.
    fn tool(&self, dir: &Path) {
        write(&dir.join(TOOL), "#!/bin/sh");
        mode(&dir.join(TOOL), 0o755);
    }

    fn settings<'a>(&self, command: &'a mut Command, env: &Env) -> &'a mut Command {
        command
            .current_dir(&self.root)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", self.at("home"))
            .env("TMPDIR", self.at("temp"))
            .env(DB, self.db())
            .env("KUREHA_DISCORD_TOKEN_FILE", self.at("token/discord"))
            .env("KUREHA_MODEL", r#"["/bin/echo"]"#)
            .env("KUREHA_MODEL_NO_TOOLS", format!("/bin/echo,{TOOL}"));
        for (name, value) in env {
            match value.is_empty() {
                true => command.env_remove(name),
                false => command.env(name, value),
            };
        }
        command
    }

    /// The built program with `env` over this case's settings, one set to nothing being taken away.
    // It ends by itself: a start has a wrong person's id, and every other wait has a deadline.
    #[allow(clippy::disallowed_methods)]
    fn kureha_in(&self, dir: &Path, args: &[&str], env: &Env) -> Said {
        let mut command = Command::new(env!("CARGO_BIN_EXE_kureha"));
        let command = self.settings(command.args(args), env);
        let out = command
            .current_dir(dir)
            .env("KUREHA_PERSON_ID", "nobody")
            .output()
            .unwrap();
        let text = |b: Vec<u8>| String::from_utf8(b).unwrap();
        Said {
            ok: out.status.success(),
            out: text(out.stdout),
            err: text(out.stderr),
        }
    }

    fn kureha(&self, args: &[&str], env: &Env) -> Said {
        self.kureha_in(&self.root, args, env)
    }

    /// A start that stops at the person's id: what it said.
    fn bot(&self, env: &Env) -> String {
        let said = self.kureha(&["bot"], env);
        assert!(!said.ok, "the bot started: {}", said.all());
        said.err
    }

    /// The first step for `number`, which must show the folder.
    #[track_caller]
    fn first(&self, number: i64) -> Said {
        let said = self.kureha(&["folders", "--open", &number.to_string()], &vec![]);
        assert!(said.ok && said.out.contains(NOTHING_YET), "{}", said.all());
        said
    }

    fn second(&self, number: i64, code: &str) -> Said {
        let number = number.to_string();
        self.kureha(&["folders", "--open", &number, "--code", code], &vec![])
    }

    /// Both steps, which must take the folder back.
    #[track_caller]
    fn take_back(&self, number: i64) -> Said {
        let said = self.second(number, &self.first(number).code());
        assert!(said.ok && said.out.contains(OPENED), "{}", said.all());
        said
    }

    /// A start in a process of its own: `model` with what its child got of each of `files`, or why
    /// no model runs.
    // Every wait of the second process has a deadline of its own.
    #[allow(clippy::disallowed_methods)]
    fn start(&self, env: &Env, files: &[PathBuf]) -> String {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command.args(["--exact", "in_a_process_of_its_own", "--nocapture"]);
        let out = self
            .settings(&mut command, env)
            .env(TRY, serde_json::to_string(files).unwrap())
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&out.stdout).into_owned();
        let came = said.split_once(CAME).and_then(|(_, a)| a.lines().next());
        came.unwrap_or_else(|| {
            let err = String::from_utf8_lossy(&out.stderr);
            panic!("the second process failed:\n{said}\n{err}")
        })
        .to_string()
    }

    fn conn(&self) -> Connection {
        store::open(&self.db()).unwrap()
    }

    /// Writes `path` down as a start of before #342 did, and gives its number.
    fn row(&self, path: &Path) -> i64 {
        let conn = self.conn();
        let now = Timestamp::now().to_string();
        let add = "INSERT INTO desk_folder (account, path, at) VALUES (1, ?1, ?2)";
        conn.execute(add, params![text(path), now]).unwrap();
        conn.last_insert_rowid()
    }

    /// A look-up in `folder`, handed over or only offered.
    fn job(&self, key: &str, folder: &Path, state: &str, called: bool) {
        let now = Timestamp::now().to_string();
        let called = called.then(|| now.clone());
        self.conn()
            .execute(
                "INSERT INTO job (account, key, request, state, made_at, minutes, cost_limit_micros,
                   currency, wait_hours, stop_work_minutes, stop_hours, desk, folder, command,
                   called_at, taken, worked_seconds, cost_micros, cost_final, asked_no)
                 VALUES (1, ?1, 'made-up', ?2, ?3, 1, 1, 'USD', 1, 1, 1, 'desk', ?4, '[]', ?5,
                   0, 0, 0, 0, 0)",
                params![key, state, now, text(folder), called],
            )
            .unwrap();
    }

    /// The record's folders, sorted, and its events of a folder taken back. Nothing is made for it.
    fn rows(&self) -> Vec<PathBuf> {
        rows_of(&self.db())
    }

    fn events(&self) -> Vec<(String, String)> {
        let conn = reader(&self.db());
        let mut all = conn
            .prepare("SELECT \"ref\", detail FROM event WHERE kind = 'folder_opened' ORDER BY id")
            .unwrap();
        let all = all.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        all.map(Result::unwrap).collect()
    }

    fn env_file(&self) -> PathBuf {
        self.at("home/.config/kureha/env")
    }

    /// The service's settings file with `lines`.
    fn service(&self, lines: &str) {
        write(&self.env_file(), lines);
        mode(&self.env_file(), 0o600);
    }

    /// `path` as a relative one, read from where the service runs.
    fn relative_there(&self, path: &Path) -> String {
        match cfg!(target_os = "macos") {
            true => text(path).trim_start_matches('/').to_string(),
            false => format!("../{}", text(path.strip_prefix(&self.root).unwrap())),
        }
    }
}

fn reader(db: &Path) -> Connection {
    Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap()
}

fn rows_of(db: &Path) -> Vec<PathBuf> {
    if !db.exists() {
        return Vec::new();
    }
    let conn = reader(db);
    let mut all = conn
        .prepare("SELECT path FROM desk_folder ORDER BY path")
        .unwrap();
    let all = all.query_map([], |r| r.get::<_, String>(0)).unwrap();
    all.map(|r| PathBuf::from(r.unwrap())).collect()
}

/// Not a test of its own: the second process of the others.
#[tokio::test]
async fn in_a_process_of_its_own() {
    let Ok(files) = std::env::var(TRY) else {
        return;
    };
    let isolation = match Isolation::for_bot_or_no_model() {
        Ok(ForBot::Model(isolation)) => isolation,
        Ok(ForBot::NoModel { why, .. }) => {
            println!("{CAME}{}", why.word());
            return;
        }
        Err(e) => {
            println!("{CAME}error: {}", e.to_string().replace('\n', " "));
            return;
        }
    };
    let mut argv: Vec<String> = ["/bin/sh", "-c", TRIES, "sh"].map(String::from).into();
    argv.extend(serde_json::from_str::<Vec<String>>(&files).unwrap());
    let answer = ChildModel::isolated(argv, isolation)
        .ask_within(&Arc::new(Children::new()), String::new(), WATCHDOG)
        .await
        .unwrap();
    let got: Vec<&str> = answer.split_whitespace().collect();
    println!("{CAME}{}", ["model", &got.join(" ")].join(" ").trim());
}

/// How the command can be missing from a folder that is its place.
struct Missing {
    what: &'static str,
    /// `PATH`, with `{in}` for the folder in the one that is set.
    path: &'static str,
    /// Where the command is meanwhile, if anywhere.
    elsewhere: Option<&'static str>,
}

const MISSING: [Missing; 3] = [
    Missing {
        what: "nowhere",
        path: "{in}:/usr/bin:/bin",
        elsewhere: None,
    },
    Missing {
        what: "later",
        path: "{in}:{root}/second:/usr/bin:/bin",
        elsewhere: Some("second"),
    },
    Missing {
        what: "relative",
        path: "second:{in}:/usr/bin:/bin",
        elsewhere: Some("second"),
    },
];

impl Missing {
    /// The settings of a start, with the folder that is the command's place.
    fn env(&self, case: &Case, place: &Path) -> Env {
        if let Some(dir) = self.elsewhere {
            case.tool(&case.at(dir));
        }
        let path = self.path.replace("{in}", text(place));
        vec![
            ("PATH", path.replace("{root}", text(&case.root)).into()),
            ("KUREHA_MODEL", format!(r#"["{TOOL}"]"#).into()),
        ]
    }
}

/// Each of the three settings, with a folder that has `bin` in it, where the command belongs.
fn each_setting(case: &Case) -> Vec<(&'static str, OsString, PathBuf)> {
    let desk = case.folder("desk");
    let (mail, calendar) = (case.at("outer/mail"), case.at("outer/cal"));
    for part in ["cur", "new", "tmp"] {
        std::fs::create_dir_all(mail.join(part)).unwrap();
    }
    write(&calendar.join("today.json"), "{}");
    for folder in [&desk, &mail, &calendar] {
        std::fs::create_dir_all(folder.join("bin")).unwrap();
    }
    vec![
        (DESK, desk.clone().into(), desk),
        (MAIL, mail.clone().into(), mail),
        (CALENDAR, calendar.join("today.json").into(), calendar),
    ]
}

#[test]
fn a_folder_the_missing_command_belongs_in_is_refused_and_not_written_down() {
    let mut wrong = Vec::new();
    for missing in MISSING {
        let case = Case::new(missing.what);
        for (name, value, folder) in each_setting(&case) {
            let mut env = missing.env(&case, &folder.join("bin"));
            env.push((name, value));
            let said = case.bot(&env);
            let rows = case.rows();
            if rows.contains(&folder) || !said.contains(PLACE) {
                wrong.push(format!("{} {name}: {rows:?}: {said}", missing.what));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn the_command_come_back_runs_in_a_folder_that_was_set_while_it_was_missing() {
    if !common::sandbox_gate(
        "the_command_come_back_runs_in_a_folder_that_was_set_while_it_was_missing",
    ) {
        return;
    }
    let mut wrong = Vec::new();
    for missing in MISSING {
        let case = Case::new(&format!("back-{}", missing.what));
        for (name, value, folder) in each_setting(&case) {
            let mut env = missing.env(&case, &folder.join("bin"));
            env.push((name, value));
            case.bot(&env);
            env.pop();
            case.tool(&folder.join("bin"));
            let came = case.start(&env, &[folder.join("bin").join(TOOL)]);
            if came != "model read" {
                wrong.push(format!("{} {name}: {came}", missing.what));
            }
            std::fs::remove_file(folder.join("bin").join(TOOL)).unwrap();
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn doctor_says_the_same_in_the_shell_and_of_the_service() {
    let mut wrong = Vec::new();
    for missing in &MISSING[..2] {
        let case = Case::new(&format!("doctor-{}", missing.what));
        let good = case.folder("good");
        std::fs::create_dir_all(good.join("cur")).unwrap();
        for (name, value, folder) in each_setting(&case) {
            // Doctor does not judge the calendar's folder.
            if name == CALENDAR {
                continue;
            }
            let env = missing.env(&case, &folder.join("bin"));
            for (value, faulty) in [(value, true), (good.clone().into(), false)] {
                let mut shell = env.clone();
                shell.push((name, value.clone()));
                shell.push((DB, case.db().into()));
                shell.push(("KUREHA_DESK", r#"["/bin/echo"]"#.into()));
                let said = case.kureha(&["doctor"], &shell).out;
                let mut fails = said.lines().filter(|l| l.starts_with("FAIL"));
                if fails.any(|l| l.contains(PLACE)) != faulty {
                    wrong.push(format!("shell {} {name} {faulty}: {said}", missing.what));
                }
                let lines = shell.iter().map(|(name, value)| {
                    let value = value.to_str().unwrap();
                    // As the person writes a value with quotes in it.
                    match value.contains('"') {
                        true => format!("{name}='{value}'"),
                        false => format!("{name}={value}"),
                    }
                });
                case.service(&lines.collect::<Vec<_>>().join("\n"));
                let said = case.kureha(&["doctor"], &vec![]).out;
                std::fs::remove_file(case.env_file()).unwrap();
                // On Linux that line names no value of the file.
                let words = match (cfg!(target_os = "macos"), name) {
                    (true, _) => PLACE,
                    (false, MAIL) => "KUREHA_MAIL_DIR のフォルダに、モデルの子プロセスから守れない",
                    (false, _) => "KUREHA_DESK_DIR（調べもの係のフォルダ",
                };
                let line = said.lines().find(|l| l.contains(" service: "));
                let line = line.unwrap_or_else(|| panic!("{said}"));
                if line.contains(words) != faulty {
                    wrong.push(format!("service {} {name} {faulty}: {line}", missing.what));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// A folder written down by mistake, by itself and by a link, with the command in it, beside another.
fn mistaken(case: &Case) -> (PathBuf, PathBuf, PathBuf, Env) {
    let (folder, other) = (case.folder("mistake"), case.folder("other"));
    case.tool(&folder.join("bin"));
    let link = case.at("outer/link");
    symlink(&folder, &link).unwrap();
    assert_eq!([&folder, &link, &other].map(|f| case.row(f)), [1, 2, 3]);
    let path = format!("{}:/usr/bin:/bin", text(&folder.join("bin")));
    let model = format!(r#"["{TOOL}"]"#);
    let env = vec![("PATH", path.into()), ("KUREHA_MODEL", model.into())];
    (folder, link, other, env)
}

#[test]
fn two_steps_take_one_folder_out_of_the_record_with_every_path_to_it() {
    let case = Case::new("steps");
    let (folder, link, other, env) = mistaken(&case);

    let log = case.bot(&env);
    let line = log.lines().find(|l| l.contains(text(&folder)));
    let line = line.unwrap_or_else(|| panic!("{log}"));
    assert!(line.contains("kureha folders"), "{line}");
    assert!(line.contains("守れません"), "{line}");
    for setting in [DESK, MAIL, CALENDAR, "記録できませんでした"] {
        assert!(!line.contains(setting), "{line}");
    }

    let list = case.kureha(&["folders"], &vec![]);
    assert!(list.ok, "{}", list.all());
    for words in [
        format!("  1  {}\n", text(&folder)),
        format!("     {} からも、", text(&link)),
        format!("  3  {}\n", text(&other)),
    ] {
        assert!(list.out.contains(&words), "{words}: {}", list.out);
    }

    let all = case.rows();
    let first = case.first(1);
    assert!(first.out.contains(text(&folder)) && first.out.contains(text(&link)));
    assert!(first.out.contains("  notes\n"), "{}", first.out);
    assert_eq!(case.rows(), all, "the first step changed the record");
    assert_eq!(case.events(), []);

    let done = case.take_back(1);
    assert!(done.out.contains(text(&folder)) && done.out.contains(text(&link)));
    assert_eq!(case.rows(), [other]);
    assert_eq!(case.events(), [("1".to_string(), "paths=2".to_string())]);
    let conn = reader(&case.db());
    let paths = "SELECT count(*) FROM event WHERE \"ref\" LIKE '%/%' OR detail LIKE '%/%'";
    let paths: i64 = conn.query_row(paths, [], |r| r.get(0)).unwrap();
    assert_eq!(paths, 0, "an event has a path");
}

#[test]
fn a_start_after_it_has_a_model_that_reads_this_folder_alone() {
    if !common::sandbox_gate("a_start_after_it_has_a_model_that_reads_this_folder_alone") {
        return;
    }
    let case = Case::new("model");
    let (folder, _, other, env) = mistaken(&case);
    let files = [folder.join("notes"), other.join("notes")];
    assert_eq!(case.start(&env, &files), "too_wide_recorded");
    case.take_back(1);
    assert_eq!(case.start(&env, &files), "model read refused");
}

/// That neither step takes folder 1 back with `env`, and each says `words`.
#[track_caller]
fn refuses(case: &Case, when: &str, env: &Env, code: &str, words: &[&str]) {
    let (rows, events) = (case.rows(), case.events());
    let steps: [&[&str]; 2] = [
        &["folders", "--open", "1"],
        &["folders", "--open", "1", "--code", code],
    ];
    for args in steps {
        let said = case.kureha(args, env);
        let mut words = words.iter().chain(&["何も変えていません"]);
        let told = words.all(|w| said.err.contains(w));
        assert!(!said.ok && told, "{when}, {args:?}: {}", said.all());
    }
    assert_eq!(case.rows(), rows, "{when}");
    assert_eq!(case.events(), events, "{when}");
}

#[test]
fn a_folder_a_setting_still_names_stays() {
    let case = Case::new("set");
    let folder = case.folder("mistake");
    write(&folder.join("today.json"), "{}");
    case.row(&folder);
    let link = case.at("outer/link");
    symlink(&folder, &link).unwrap();
    let code = case.first(1).code();
    let today = folder.join("today.json");
    let named = [&folder, &folder, &today, &link];
    for (name, value) in [DESK, MAIL, CALENDAR, DESK].into_iter().zip(named) {
        let env = set(name, value);
        refuses(&case, "in the shell", &env, &code, &["いまの設定", name]);
        // The record is the shell's: its setting is there beside the service's.
        case.service(&format!("{name}={}", text(value)));
        let words = ["いまの設定", "サービスの", name];
        refuses(&case, "of the service", &vec![], &code, &words);
    }
    // A relative path is read from where each of the two runs.
    case.service(&format!("{MAIL}={}", case.relative_there(&folder)));
    let words = ["サービスの", MAIL];
    refuses(&case, "the service's", &vec![], &code, &words);
    std::fs::remove_file(case.env_file()).unwrap();
    let env = set(MAIL, "outer/mistake");
    refuses(&case, "the shell's", &env, &code, &[MAIL]);
    assert!(case.second(1, &code).ok, "nothing stands in the way now");
    assert_eq!(case.rows(), Vec::<PathBuf>::new());
}

#[test]
fn a_service_whose_settings_cannot_be_told_keeps_every_folder() {
    let case = Case::new("untold");
    case.row(&case.folder("mistake"));
    let code = case.first(1).code();
    let untold = ["サービスの設定を確かめられない"];
    case.service("KUREHA_PERSON_ID=1");
    mode(&case.env_file(), 0o000);
    let closed = std::fs::read(case.env_file()).is_err();
    refuses(&case, "closed", &vec![], &code, &untold);
    mode(&case.env_file(), 0o600);
    assert!(closed, "this user (root?) reads every file");
    // A line that goes on, which systemd alone reads.
    case.service("KUREHA_PERSON_ID=1\\\n2");
    refuses(&case, "not read", &vec![], &code, &untold);
    case.service("KUREHA_PERSON_ID=1");
    let unit = case.at(match cfg!(target_os = "macos") {
        true => "home/Library/LaunchAgents/io.github.suisya-systems.kureha.plist",
        false => "home/.config/systemd/user/kureha.service",
    });
    write(&unit, "another one");
    refuses(&case, "another service", &vec![], &code, &untold);
    std::fs::remove_file(&unit).unwrap();
    assert!(case.second(1, &code).ok);
}

#[test]
fn a_folder_a_look_up_was_handed_to_stays() {
    for (what, called_in) in [
        ("itself", "outer/mistake"),
        ("inside", "outer/mistake/deep/er"),
        ("around", "outer"),
        ("now a link", "outer/was"),
    ] {
        let case = Case::new(&format!("handed-{}", what.replace(' ', "-")));
        let folder = case.folder("mistake");
        case.row(&folder);
        symlink(&folder, case.at("outer/was")).unwrap();
        let code = case.first(1).code();
        case.job("a", &case.at(called_in), "ended", true);
        let words = ["調べものを渡したことがある"];
        refuses(&case, what, &vec![], &code, &words);
    }
    // One that was never handed over does not count.
    let case = Case::new("offered");
    let folder = case.folder("mistake");
    case.row(&folder);
    case.job("a", &folder, "offered", false);
    case.job("b", &folder, "dismissed", false);
    case.take_back(1);
}

#[test]
fn what_cannot_be_shown_or_is_not_there_stays() {
    let case = Case::new("not-shown");
    let folder = case.folder("mistake");
    std::fs::create_dir(folder.join("shut")).unwrap();
    case.row(&folder);
    let code = case.first(1).code();
    mode(&folder.join("shut"), 0o000);
    let shut = std::fs::read_dir(folder.join("shut")).is_err();
    let words = ["中を確かめられない"];
    refuses(&case, "a shut folder", &vec![], &code, &words);
    mode(&folder.join("shut"), 0o755);
    assert!(shut, "this user (root?) lists every folder");

    let wrong = case.second(1, "0000000000000000");
    assert!(!wrong.ok && wrong.out.contains(CHANGED), "{}", wrong.all());
    assert_eq!(wrong.code(), code);

    for number in ["2", "x", "-1", ""] {
        for args in [
            vec!["folders", "--open", number],
            vec!["folders", "--open", number, "--code", &code],
        ] {
            let said = case.kureha(&args, &vec![]);
            let told = said.err.contains("記録にありません");
            assert!(!said.ok && told, "{number}: {}", said.all());
        }
    }

    let held = case.at("store/kureha.db.running");
    let file = std::fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(held)
        .unwrap();
    file.try_lock().unwrap();
    let said = case.second(1, &code);
    let told = said.err.contains("kureha bot が動いている");
    assert!(!said.ok && told, "{}", said.all());
    // What changes nothing needs no stop.
    assert_eq!(case.first(1).code(), code);
    drop(file);

    let newer = store::SCHEMA_VERSION + 1;
    let conn = case.conn();
    conn.pragma_update(None, "user_version", newer).unwrap();
    refuses(&case, "a newer record", &vec![], &code, &["新しい kureha"]);
    assert!(!case.kureha(&["folders"], &vec![]).ok);
    conn.pragma_update(None, "user_version", store::SCHEMA_VERSION)
        .unwrap();
    assert_eq!(case.rows(), [folder]);
    assert_eq!(case.events(), []);
    assert!(case.second(1, &code).ok);

    let none = case.kureha(&["folders"], &set(DB, case.at("none/kureha.db")));
    let told = none.err.contains("記録がありません");
    assert!(!none.ok && told, "{}", none.all());
    assert!(!case.at("none").exists());
}

#[test]
fn a_code_holds_for_what_was_shown_alone() {
    /// What changes between the two steps.
    type Change = fn(&Case);
    let changes: [(&str, Change); 7] = [
        ("a file is added", |c| write(&c.at("outer/a/key"), "x")),
        ("a file is added deep", |c| {
            write(&c.at("outer/a/one/two/three/key"), "x")
        }),
        ("the link is turned", |c| {
            std::fs::remove_file(c.at("outer/link")).unwrap();
            symlink(c.at("outer/b"), c.at("outer/link")).unwrap();
        }),
        ("the folder is another one", |c| {
            // The first one stays, so that its inode cannot be given again.
            std::fs::rename(c.at("outer/a"), c.at("outer/old")).unwrap();
            std::fs::create_dir_all(c.at("outer/a/one/two/three")).unwrap();
        }),
        ("the record is a copy", |c| {
            std::fs::rename(c.db(), c.at("old.db")).unwrap();
            std::fs::copy(c.at("old.db"), c.db()).unwrap();
        }),
        ("the one around it is gone", |c| {
            c.conn()
                .execute("DELETE FROM desk_folder WHERE id = 1", [])
                .unwrap();
        }),
        ("the one inside it is gone", |c| {
            c.conn()
                .execute("DELETE FROM desk_folder WHERE id = 3", [])
                .unwrap();
        }),
    ];
    for (n, (what, change)) in changes.into_iter().enumerate() {
        let case = Case::new(&format!("code-{n}"));
        for folder in ["outer/a/one/two/three", "outer/b"] {
            std::fs::create_dir_all(case.at(folder)).unwrap();
        }
        symlink(case.at("outer/a"), case.at("outer/link")).unwrap();
        for path in ["outer", "outer/link", "outer/a/one"] {
            case.row(&case.at(path));
        }
        let code = case.first(2).code();
        change(&case);
        let rows = case.rows();
        let said = case.second(2, &code);
        let told = said.out.contains(CHANGED) && said.out.contains(NOTHING_YET);
        assert!(!said.ok && told, "{what}: {}", said.all());
        assert_ne!(said.code(), code, "{what}");
        assert_eq!(case.rows(), rows, "{what}");
        assert_eq!(case.events(), [], "{what}");
        // The new code is for what is shown now.
        assert!(case.second(2, &said.code()).ok, "{what}");
    }
}

#[test]
fn the_first_step_shows_what_the_person_must_know() {
    let case = Case::new("shown");
    let folder = case.folder("mistake");
    write(&folder.join("a/first"), "x");
    write(&folder.join("z/key"), "content-secret");
    mode(&folder.join("z/key"), 0o600);
    write(&folder.join("odd\u{1b}[31m\nname"), "x");
    let (outer, inner) = (case.at("outer"), folder.join("a"));
    for path in [&folder, &outer, &inner] {
        case.row(path);
    }
    let said = case.first(1).out;
    let key = format!("  z/key{OWN}\n");
    let (key, plain) = (said.find(&key), said.find("  a/first\n"));
    assert!(key.is_some() && key < plain, "{said}");
    assert!(!said.contains('\u{1b}') && !said.contains("content-secret"));
    assert!(!said.lines().any(|l| l == "name"), "{said}");
    let around = format!("記録にある {} の中にもあります", text(&outer));
    let inside = format!("中にある {} は記録に残る", text(&inner));
    assert!(said.contains(&around) && said.contains(&inside), "{said}");

    // More keys than are shown are counted.
    for n in 0..60 {
        let path = folder.join(format!("keys/{n}"));
        write(&path, "x");
        mode(&path, 0o600);
    }
    let said = case.first(1).out;
    assert!(said.contains("ほかに 11 件"), "{said}");
    assert_eq!(said.matches(OWN).count(), 50, "{said}");

    let done = case.take_back(1).out;
    let still = format!("{} の中にもあるので、まだ読ませません", text(&outer));
    assert!(done.contains(&still), "{done}");

    let (empty, absent) = ("中には何もありません", "そこに何もありません");
    for (n, path, words) in [(4, "empty", empty), (5, "gone", absent)] {
        assert_eq!(case.row(&case.at(path)), n);
        assert!(case.first(n).out.contains(words));
        case.take_back(n);
    }
}

#[test]
fn a_record_of_an_older_form_stays_in_it() {
    let case = Case::new("older");
    let folder = case.folder("mistake");
    case.row(&folder);
    // The last version with the table of the folders and not yet that of the look-ups.
    const BEFORE_JOBS: i64 = 24;
    let conn = case.conn();
    for table in ["job_card", "job"] {
        conn.execute_batch(&format!("DROP TABLE {table};")).unwrap();
    }
    conn.pragma_update(None, "user_version", BEFORE_JOBS)
        .unwrap();
    drop(conn);
    let files = || {
        let all = std::fs::read_dir(case.at("store")).unwrap();
        let mut all: Vec<_> = all.map(|e| e.unwrap().file_name()).collect();
        // The mark a bot holds, which is no part of the record.
        all.retain(|name| name != "kureha.db.running");
        all.sort();
        all
    };
    let before = (std::fs::read(case.db()).unwrap(), files());
    assert!(case.kureha(&["folders"], &vec![]).ok);
    let code = case.first(1).code();
    assert!(!case.second(1, "0").ok);
    assert!(before == (std::fs::read(case.db()).unwrap(), files()));
    assert!(case.second(1, &code).ok);
    assert_eq!(files(), before.1, "a backup was made");
    assert_eq!(case.rows(), Vec::<PathBuf>::new());
    assert_eq!(case.events().len(), 1);
    let version = reader(&case.db()).pragma_query_value(None, "user_version", |r| r.get(0));
    assert_eq!(version, Ok(BEFORE_JOBS));
}

#[test]
fn the_record_is_the_services_unless_the_shell_names_one() {
    let case = Case::new("which");
    let record = |path: &str, folder: &str| {
        let db = case.at(path);
        std::fs::create_dir_all(db.parent().unwrap()).unwrap();
        let conn = store::open(&db).unwrap();
        let folder = case.folder(folder);
        let add = "INSERT INTO desk_folder (account, path, at) VALUES (1, ?1, 'made-up')";
        conn.execute(add, [text(&folder)]).unwrap();
        db
    };
    let of_service = record("of-service/kureha.db", "one");
    record("state/kureha/kureha.db", "two");
    record("shell-state/kureha/kureha.db", "three");
    let named = record("named/kureha.db", "four");
    let state = case.at("shell-state");
    let lists = |env: &[(&'static str, &Path)], folder: &str| {
        // No `KUREHA_DB` of the shell, but for the one in `env`.
        let mut all: Env = vec![(DB, "".into()), ("XDG_STATE_HOME", state.clone().into())];
        all.extend(env.iter().map(|(name, value)| (*name, value.into())));
        let said = case.kureha_in(&case.at("empty"), &["folders"], &all);
        let path = format!("{}\n", text(&case.at("outer").join(folder)));
        let told = said.ok && said.out.contains(&path);
        assert!(told, "{folder}: {}", said.all());
    };
    lists(&[], "three");
    case.service(&format!("{DB}={}", case.relative_there(&of_service)));
    lists(&[], "one");
    case.service(&format!("XDG_STATE_HOME={}", text(&case.at("state"))));
    lists(&[], "two");
    lists(&[(DB, &named)], "four");
}
