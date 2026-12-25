//! kureha#341: a start that stops early, on any other setting, still leaves the outside program's
//! folder in the record, so that no later start lets a model child read it; and the person can see
//! that the folder is known before a key goes in, on the start's own line and in `kureha doctor`.
//!
//! Each start is the built program with a cleared environment, made-up files and one wrong setting,
//! so it always stops before Discord. What a model child may read is then tried by a real one under
//! the bot's own isolation, in a process of its own, beside a control outside the isolation, as in
//! `desk_folder.rs`.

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

/// Tells the second process which files to try, as a JSON array.
const TRY: &str = "KUREHA_TEST_EARLY_TRY";
const NOT_STARTED: &str = "<<not started>>";
const ANSWERED: &str = "<<answered>>";
/// The hang watchdog of a model child.
const WATCHDOG: Duration = Duration::from_secs(20);

const DIR: &str = "KUREHA_DESK_DIR";
const DB: &str = "KUREHA_DB";
const PERSON: &str = "KUREHA_PERSON_ID";
/// A wrong setting read before the record opens, and one read after.
const BEFORE: (&str, &str) = (PERSON, "nobody");
const AFTER: (&str, &str) = ("KUREHA_BODY_DAYS", "0");

/// The start's own words, and doctor's.
const KNOWN: &str = "調べもの係のフォルダは、この kureha の記録にあります（照合番号 ";
const NOT_NOTED: &str = "調べもの係のフォルダを記録できませんでした";

/// The system's words when the isolation refuses an open.
const REFUSED: &str = if cfg!(target_os = "macos") {
    "Operation not permitted"
} else {
    "Permission denied"
};

/// Reads each file it is given by its path, and by a link of its own: one line a try.
const TRIES: &str = r#"
export LC_ALL=C
n=0
t() {
  words=$(/bin/cat "$2" 2>&1 </dev/null); status=$?
  printf '%s\t%s\t%s\n' "$1" "$status" "$(printf '%s' "$words" | /usr/bin/tr '\n' ' ')"
}
for f in "$@"; do
  t "$n" "$f"
  /bin/ln -s "$f" "link-$n"
  t "$n-by-link" "link-$n"
  n=$((n + 1))
done
echo end
"#;

struct Case {
    root: PathBuf,
}

impl Drop for Case {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

type Env = Vec<(&'static str, OsString)>;

fn write(path: &Path, content: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, format!("{content}\n")).unwrap();
}

fn mode(path: &Path, mode: u32) {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

fn set(folder: &Path) -> Env {
    vec![(DIR, folder.into())]
}

fn with(mut env: Env, more: &[(&'static str, &str)]) -> Env {
    env.extend(more.iter().map(|(k, v)| (*k, OsString::from(v))));
    env
}

impl Case {
    fn new(name: &str) -> Case {
        let root = std::env::temp_dir().join(format!("kureha-early-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for dir in ["home", "outer"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        let root = root.canonicalize().unwrap();
        write(&root.join("token/discord"), "token");
        mode(&root.join("token/discord"), 0o600);
        write(&root.join("outer/notes"), "content-plain");
        Case { root }
    }

    fn at(&self, path: &str) -> PathBuf {
        self.root.join(path)
    }

    fn db(&self) -> PathBuf {
        self.at("store/kureha.db")
    }

    /// A folder in `outer` with a file `key` in it.
    fn desk(&self, name: &str) -> PathBuf {
        let desk = self.at("outer").join(name);
        write(&desk.join("key"), "content-secret");
        desk
    }

    /// `command` with the settings every start here has, all of them right.
    fn settings<'a>(&self, command: &'a mut Command) -> &'a mut Command {
        command
            .current_dir(&self.root)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", self.at("home"))
            .env("TMPDIR", std::env::temp_dir())
            .env(DB, self.db())
            .env("KUREHA_DISCORD_TOKEN_FILE", self.at("token/discord"))
    }

    /// `kureha bot` with `env` over good settings, one set to nothing being taken away: what it
    /// said. It must stop.
    // The built program: something in `env` is wrong, so it stops by itself.
    #[allow(clippy::disallowed_methods)]
    fn bot(&self, env: &Env) -> String {
        let mut command = Command::new(env!("CARGO_BIN_EXE_kureha"));
        self.settings(command.arg("bot"))
            .env(PERSON, "1")
            .env("KUREHA_MODEL", r#"["/bin/echo"]"#)
            .env("KUREHA_MODEL_NO_TOOLS", "/bin/echo");
        for (name, value) in env {
            match value.is_empty() {
                true => command.env_remove(name),
                false => command.env(name, value),
            };
        }
        let out = command.output().unwrap();
        let said = String::from_utf8(out.stderr).unwrap();
        assert!(!out.status.success(), "the bot started: {said}");
        said
    }

    /// The paths in the record at `db`, sorted; none where there is no record.
    fn rows_of(&self, db: &Path) -> Vec<PathBuf> {
        if !db.exists() {
            return Vec::new();
        }
        let conn = kureha::store::open(db).unwrap();
        let mut rows = conn
            .prepare("SELECT path FROM desk_folder ORDER BY path")
            .unwrap();
        let rows = rows.query_map([], |r| r.get::<_, String>(0)).unwrap();
        rows.map(|r| PathBuf::from(r.unwrap())).collect()
    }

    fn rows(&self) -> Vec<PathBuf> {
        self.rows_of(&self.db())
    }

    /// The bot's isolation with `env`, and what a model child under it got of `files`; or why the
    /// bot does not start.
    // Every wait of the second process has a deadline of its own.
    #[allow(clippy::disallowed_methods)]
    fn child(&self, env: &Env, files: &[PathBuf]) -> Result<Tried, String> {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command.args(["--exact", "in_a_process_of_its_own", "--nocapture"]);
        let out = self
            .settings(&mut command)
            .env(TRY, serde_json::to_string(files).unwrap())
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

    /// The same tries outside the isolation.
    // Its commands end by themselves: they read files of a few bytes.
    #[allow(clippy::disallowed_methods)]
    fn control(&self, files: &[PathBuf]) -> Tried {
        let dir = self.at("control");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir(&dir).unwrap();
        let out = Command::new("/bin/sh")
            .args(["-c", TRIES, "sh"])
            .args(files)
            .current_dir(&dir)
            .output()
            .unwrap();
        let said = String::from_utf8(out.stdout).unwrap();
        read(said.strip_suffix("end\n").unwrap())
    }

    /// A start with `env` must work, and its child be refused each of `secret`, by the path and by
    /// a link, and read a plain file.
    fn refuses(&self, when: &str, env: &Env, secret: &[PathBuf]) {
        let files = [secret, &[self.at("outer/notes")]].concat();
        let inside = self
            .child(env, &files)
            .unwrap_or_else(|why| panic!("{when}: the bot did not start: {why}"));
        let outside = self.control(&files);
        let mut wrong = Vec::new();
        for (i, path) in files.iter().enumerate() {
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

    /// The service's settings file.
    fn env_file(&self) -> PathBuf {
        self.at("home/.config/kureha/env")
    }

    fn unit(&self) -> PathBuf {
        self.at(match cfg!(target_os = "macos") {
            true => "home/Library/LaunchAgents/io.github.suisya-systems.kureha.plist",
            false => "home/.config/systemd/user/kureha.service",
        })
    }

    /// The service as `kureha service install` writes it for the settings file `env_file`.
    fn install(&self, env_file: &Path) -> String {
        let exe = Path::new(env!("CARGO_BIN_EXE_kureha"));
        let text = match cfg!(target_os = "macos") {
            true => kureha::launchd::plist_text(exe, env_file).unwrap(),
            // Linux gives a program its own path with every link followed.
            false => kureha::service::unit_text(&exe.canonicalize().unwrap(), env_file),
        };
        std::fs::create_dir_all(self.unit().parent().unwrap()).unwrap();
        std::fs::write(self.unit(), &text).unwrap();
        text
    }

    /// The `desk folder` lines of `kureha doctor` in a shell with `env` alone.
    // The built program: each wait of its own has a deadline.
    #[allow(clippy::disallowed_methods)]
    fn doctor(&self, env: &Env) -> Vec<String> {
        let out = Command::new(env!("CARGO_BIN_EXE_kureha"))
            .arg("doctor")
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", self.at("home"))
            .envs(env.iter().map(|(k, v)| (*k, v)))
            .output()
            .unwrap();
        let said = String::from_utf8(out.stdout).unwrap();
        let lines: Vec<String> = said
            .lines()
            .filter(|l| l.contains(" desk folder: "))
            .map(String::from)
            .collect();
        let path = self.root.to_str().unwrap();
        assert!(!lines.iter().any(|l| l.contains(path)), "{lines:#?}");
        lines
    }
}

type Tried = BTreeMap<String, (String, String)>;

fn read(answer: &str) -> Tried {
    let mut out = BTreeMap::new();
    for line in answer.lines().filter(|l| !l.is_empty()) {
        let mut parts = line.splitn(3, '\t').map(String::from);
        let (name, status, words) = (parts.next(), parts.next(), parts.next());
        let told = (status.expect(answer), words.expect(answer));
        assert!(out.insert(name.unwrap(), told).is_none(), "{answer}");
    }
    out
}

/// The check code a line holds.
fn code(line: &str) -> Option<&str> {
    let (_, rest) = line.split_once("照合番号 ")?;
    let (code, _) = rest.split_once('）')?;
    let right = code.len() == 8 && code.bytes().all(|b| b.is_ascii_hexdigit());
    right.then_some(code)
}

/// Whether `lines` are as `want` says, in this order: how each begins, and what it holds.
#[track_caller]
fn are(when: &str, lines: &[String], want: &[(&str, &[&str])]) {
    let right = lines.len() == want.len()
        && lines.iter().zip(want).all(|(line, (kind, words))| {
            line.starts_with(kind) && words.iter().all(|w| line.contains(w))
        });
    assert!(right, "{when}: {lines:#?}\nwanted: {want:#?}");
}

const SERVICE: &str = "サービスの設定のフォルダ";
const SHELL: &str = "このシェルの設定のフォルダ";
const BOTH: &str = "サービスとこのシェルの設定のフォルダ";
const NOT_YET: &str = "まだ記録にありません";

/// Not a test of its own: the second process of the others, which say what to try.
#[tokio::test]
async fn in_a_process_of_its_own() {
    let Ok(files) = std::env::var(TRY) else {
        return;
    };
    let isolation = match Isolation::for_bot() {
        Ok(isolation) => isolation,
        Err(e) => {
            println!("{NOT_STARTED}{e}");
            return;
        }
    };
    let mut argv: Vec<String> = ["/bin/sh", "-c", TRIES, "sh"].map(String::from).into();
    argv.extend(serde_json::from_str::<Vec<String>>(&files).unwrap());
    let answer = ChildModel::isolated(argv, isolation)
        .ask_within(&Arc::new(Children::new()), String::new(), WATCHDOG)
        .await
        .unwrap();
    println!("{ANSWERED}\n{answer}\n");
}

#[test]
fn a_start_that_stops_on_any_other_setting_leaves_the_folder_in_the_record() {
    let case = Case::new("each");
    write(&case.at("open-token"), "token");
    mode(&case.at("open-token"), 0o644);
    let open = case.at("open-token");
    let claude = r#"["claude","-p"]"#;
    let mut wrong = Vec::new();
    for (n, (name, value, words)) in [
        ("KUREHA_MODEL", "", "KUREHA_MODEL is not set"),
        ("KUREHA_MODEL", "x", "KUREHA_MODEL is not a JSON"),
        ("KUREHA_MODEL", claude, "切ってありません"),
        (PERSON, "", "KUREHA_PERSON_ID is not set"),
        (PERSON, "nobody", PERSON),
        ("KUREHA_MODEL_API_HOSTS", "a b", "KUREHA_MODEL_API_HOSTS"),
        ("KUREHA_MODEL_ENV", "1x", "KUREHA_MODEL_ENV"),
        (
            "KUREHA_DISCORD_TOKEN_FILE",
            open.to_str().unwrap(),
            "token file",
        ),
        ("KUREHA_DAILY_CAP", "x", "KUREHA_DAILY_CAP"),
        ("KUREHA_MAIL_DAILY_CAP", "x", "KUREHA_MAIL_DAILY_CAP"),
        (
            "KUREHA_UNREADABLE_MINUTES",
            "0",
            "KUREHA_UNREADABLE_MINUTES",
        ),
        ("KUREHA_TIME_ZONE", "No/Where", "KUREHA_TIME_ZONE"),
        ("KUREHA_HISTORY_TURNS", "x", "KUREHA_HISTORY_TURNS"),
        ("KUREHA_HISTORY_CHARS", "x", "KUREHA_HISTORY_CHARS"),
        ("KUREHA_LIST_TIMES", "x", "KUREHA_LIST_TIMES"),
        ("KUREHA_NON_URGENT_CAP", "x", "KUREHA_NON_URGENT_CAP"),
        ("KUREHA_AWAITED_DAYS", "0", "KUREHA_AWAITED_DAYS"),
        ("KUREHA_MAIL_MINUTES", "0", "KUREHA_MAIL_MINUTES"),
        ("KUREHA_MAIL_WINDOW_DAYS", "0", "KUREHA_MAIL_WINDOW_DAYS"),
        ("KUREHA_STALE_MINUTES", "0", "KUREHA_STALE_MINUTES"),
        ("KUREHA_MAIL_SILENT_HOURS", "0", "KUREHA_MAIL_SILENT_HOURS"),
        (AFTER.0, AFTER.1, AFTER.0),
    ]
    .into_iter()
    .enumerate()
    {
        let desk = case.desk(&format!("desk-{n}"));
        let said = case.bot(&with(set(&desk), &[(name, value)]));
        let known = said.lines().find(|l| l.contains(KNOWN));
        if !said.contains(words)
            || !case.rows().contains(&desk)
            || known.and_then(code).is_none()
            || said.contains(desk.to_str().unwrap())
        {
            wrong.push(format!("{name}={value}: {said}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn a_child_cannot_read_the_folder_of_a_start_that_stopped_early() {
    if !common::sandbox_gate("a_child_cannot_read_the_folder_of_a_start_that_stopped_early") {
        return;
    }
    for (name, early) in [("before", BEFORE), ("after", AFTER)] {
        let case = Case::new(name);
        let desk = case.desk("desk");
        case.bot(&with(set(&desk), &[early]));
        assert_eq!(case.rows(), std::slice::from_ref(&desk), "{early:?}");
        case.refuses(name, &vec![], &[desk.join("key")]);
    }
}

#[test]
fn a_link_turned_before_and_after_a_start_that_stopped_opens_no_folder() {
    if !common::sandbox_gate("a_link_turned_before_and_after_a_start_that_stopped_opens_no_folder")
    {
        return;
    }
    let mut both = with(vec![], &[BEFORE]);
    both.push(("KUREHA_DESK", r#"["/bin/echo"]"#.into()));
    for (name, stopped) in [("turned", with(vec![], &[BEFORE])), ("turned-desk", both)] {
        let case = Case::new(name);
        let [a, b, c] = ["a", "b", "c"].map(|n| case.desk(n));
        let link = case.at("outer/link");
        let turn = |to: &Path| {
            let _ = std::fs::remove_file(&link);
            symlink(to, &link).unwrap();
        };
        turn(&a);
        case.bot(&with(set(&link), &[AFTER]));
        turn(&b);
        // Only the record names the link here.
        case.bot(&stopped);
        assert_eq!(case.rows(), [a.clone(), b.clone(), link.clone()], "{name}");
        turn(&c);
        let keys = [&a, &b, &c, &link].map(|folder| folder.join("key"));
        case.refuses(name, &set(&link), &keys);
        case.refuses(name, &vec![], &keys);
    }
}

#[test]
fn a_folder_that_could_never_be_let_go_of_is_said_and_not_written() {
    let case = Case::new("never");
    let desk = case.desk("desk");
    write(&desk.join("model"), "#!/bin/sh");
    mode(&desk.join("model"), 0o755);
    let model = format!("[{:?}]", desk.join("model").to_str().unwrap());
    let named = case.desk("デスク");
    let mut wrong = Vec::new();
    for (what, env) in [
        ("the home", with(set(&case.at("home")), &[BEFORE])),
        ("the model", with(set(&desk), &[("KUREHA_MODEL", &model)])),
        ("a name", with(set(&named), &[BEFORE])),
    ] {
        let said = case.bot(&env);
        if !said.contains(NOT_NOTED) || said.contains(KNOWN) || !case.rows().is_empty() {
            wrong.push(format!("{what}: {said}{:?}", case.rows()));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn the_home_is_not_written_while_the_settings_do_not_say_which_it_is() {
    if !common::sandbox_gate("the_home_is_not_written_while_the_settings_do_not_say_which_it_is") {
        return;
    }
    let case = Case::new("no-home");
    let home = case.at("home");
    let said = case.bot(&with(set(&home), &[("HOME", ""), BEFORE]));
    assert!(said.contains(NOT_NOTED) && said.contains("HOME"), "{said}");
    assert_eq!(case.rows(), Vec::<PathBuf>::new());
    // With the home known and the folder's setting gone, nothing of it stops the next start.
    case.refuses("the home is back", &vec![], &[]);
}

#[test]
fn a_start_with_no_folder_ever_given_makes_and_says_nothing_new() {
    let case = Case::new("none");
    let refused = ("KUREHA_MODEL", r#"["claude","-p"]"#);
    let said = case.bot(&with(vec![], &[refused]));
    assert_eq!(said.lines().count(), 1, "{said}");
    assert!(!case.at("store").exists(), "a record was made");
    let desk = case.desk("desk");
    let said = case.bot(&with(set(&desk), &[refused]));
    assert_eq!(case.rows(), [desk], "{said}");
    // A record that knows no folder is left as it is.
    let case = Case::new("none-known");
    std::fs::create_dir(case.at("store")).unwrap();
    drop(kureha::store::open(&case.db()).unwrap());
    let said = case.bot(&with(vec![], &[refused]));
    assert_eq!(said.lines().count(), 1, "{said}");
}

#[test]
fn doctor_says_whether_the_shells_folder_is_known() {
    let case = Case::new("doctor");
    let (desk, link) = (case.desk("desk"), case.at("outer/link"));
    symlink(&desk, &link).unwrap();
    let shell = |folder: &Path| {
        let mut env = set(folder);
        env.push((DB, case.db().into()));
        env
    };
    let none = case.doctor(&vec![(DB, case.db().into())]);
    are("no folder", &none, &[]);
    let known: (&str, &[&str]) = ("ok ", &[SHELL]);
    let never: (&str, &[&str]) = ("WARN", &[SHELL, NOT_YET]);
    are("before a start", &case.doctor(&shell(&link)), &[never]);
    let said = case.bot(&with(set(&link), &[BEFORE]));
    let lines = case.doctor(&shell(&link));
    are("after one", &lines, &[("ok ", &[SHELL, "記録済み"])]);
    let started = said.lines().find_map(code);
    assert!(started.is_some() && code(&lines[0]) == started, "{said}");

    // Another folder and another record give another code, and one not known yet a warning.
    let other = case.desk("other");
    are("another", &case.doctor(&shell(&other)), &[never]);
    let third = case.bot(&with(set(&other), &[BEFORE]));
    let mut elsewhere = set(&link);
    elsewhere.push((DB, case.at("store/second.db").into()));
    are("another record", &case.doctor(&elsewhere), &[never]);
    let second = case.bot(&with(elsewhere.clone(), &[BEFORE]));
    are("known there", &case.doctor(&elsewhere), &[known]);
    let codes = [&said, &second, &third].map(|s| s.lines().find_map(code).unwrap());
    assert!(
        codes[0] != codes[1] && codes[0] != codes[2] && codes[1] != codes[2],
        "{codes:?}"
    );

    std::fs::remove_file(&link).unwrap();
    let turned = case.desk("turned");
    symlink(&turned, &link).unwrap();
    are("a turned link", &case.doctor(&shell(&link)), &[never]);

    // A folder on the way this user may not enter: where the path leads is not known.
    let deep = case.desk("shut/desk");
    let shut = case.at("outer/shut");
    mode(&shut, 0o000);
    let closed = std::fs::read_dir(&shut).is_err();
    let said = case.bot(&with(set(&deep), &[BEFORE]));
    let lines = case.doctor(&shell(&deep));
    let rows = case.rows();
    mode(&shut, 0o700);
    assert!(closed, "this user (root?) enters every folder");
    assert!(rows.contains(&deep) && !said.contains(KNOWN), "{said}");
    are("shut on the way", &lines, &[never]);

    // A start that cannot write takes nothing back.
    mode(&case.db(), 0o000);
    let said = case.bot(&with(set(&desk), &[BEFORE]));
    mode(&case.db(), 0o600);
    assert!(said.contains(NOT_NOTED), "{said}");
    are("still known", &case.doctor(&shell(&desk)), &[known]);

    // A record this kureha cannot use.
    let conn = kureha::store::open(&case.db()).unwrap();
    let newer = kureha::store::SCHEMA_VERSION + 1;
    conn.pragma_update(None, "user_version", newer).unwrap();
    are("a newer record", &case.doctor(&shell(&desk)), &[never]);
}

#[test]
fn doctor_keeps_the_service_and_the_shell_apart() {
    let case = Case::new("service");
    let (known, other) = (case.desk("known"), case.desk("other"));
    case.bot(&with(set(&known), &[BEFORE]));
    let link = case.at("outer/link");
    symlink(&known, &link).unwrap();
    let shell = |folder: &Path| {
        let mut env = set(folder);
        env.push((DB, case.db().into()));
        env
    };
    let file = |folder: &Path, db: Option<&Path>| {
        let db = db.map_or(String::new(), |db| format!("\n{DB}={}", db.display()));
        write(&case.env_file(), &format!("{DIR}={}{db}", folder.display()));
        mode(&case.env_file(), 0o600);
    };
    let db = case.db();
    let service_ok: (&str, &[&str]) = ("ok ", &[SERVICE]);
    let shell_ok: (&str, &[&str]) = ("ok ", &[SHELL]);
    let shell_not: (&str, &[&str]) = ("WARN", &[SHELL, NOT_YET]);

    let install = "kureha service install";
    file(&known, Some(&db));
    let not_installed: (&str, &[&str]) = ("WARN", &[SERVICE, install]);
    are("not installed", &case.doctor(&vec![]), &[not_installed]);
    let right = case.install(&case.env_file());
    are("installed", &case.doctor(&vec![]), &[service_ok]);
    let same = case.doctor(&shell(&known));
    are("the same", &same, &[("ok ", &[BOTH])]);

    are(
        "the shell's is another folder",
        &case.doctor(&shell(&other)),
        &[service_ok, shell_not],
    );
    are(
        "another link to the folder",
        &case.doctor(&shell(&link)),
        &[service_ok, shell_not],
    );
    file(&other, Some(&db));
    are(
        "the service's is another folder",
        &case.doctor(&shell(&known)),
        &[("WARN", &[SERVICE, NOT_YET]), shell_ok],
    );
    file(&known, Some(&case.at("store/second.db")));
    are(
        "the service's is another record",
        &case.doctor(&shell(&known)),
        &[("WARN", &[SERVICE, NOT_YET]), shell_ok],
    );

    // The record at the default place knows the folder, and the file does not name it.
    let default = case.at("home/.local/state/kureha/kureha.db");
    let mut there = set(&known);
    there.push((DB, default.clone().into()));
    case.bot(&with(there, &[BEFORE]));
    file(&known, None);
    let not_named: (&str, &[&str]) = ("WARN", &[SERVICE, DB]);
    are("no record named", &case.doctor(&vec![]), &[not_named]);
    file(&known, Some(&default));
    are("named", &case.doctor(&vec![]), &[service_ok]);

    // The installed service reads another settings file, which reads too and names a folder that is
    // known too.
    case.bot(&with(shell(&other), &[BEFORE]));
    file(&known, Some(&db));
    let second = case.at("home/second/env");
    write(
        &second,
        &format!("{DIR}={}\n{DB}={}", other.display(), db.display()),
    );
    mode(&second, 0o600);
    case.install(&second);
    are("another file", &case.doctor(&vec![]), &[not_installed]);
    case.install(&case.env_file());
    are("this file again", &case.doctor(&vec![]), &[service_ok]);

    // The right file, and a line more that changes what the service gets.
    let (after, line) = match cfg!(target_os = "macos") {
        true => ("<dict>\n", "  <key>Disabled</key>\n  <true/>\n"),
        false => ("[Service]\n", "UnsetEnvironment=KUREHA_DB\n"),
    };
    let more = right.replacen(after, &format!("{after}{line}"), 1);
    assert_ne!(more, right);
    std::fs::write(case.unit(), more).unwrap();
    are("a line more", &case.doctor(&vec![]), &[not_installed]);
    std::fs::write(case.unit(), &right).unwrap();
    if !cfg!(target_os = "macos") {
        let drop_in = case.at("home/.config/systemd/user/kureha.service.d");
        std::fs::create_dir(&drop_in).unwrap();
        let lines = case.doctor(&vec![]);
        let changed: (&str, &[&str]) = ("WARN", &[SERVICE, "systemctl --user cat"]);
        are("a drop-in", &lines, &[changed]);
        assert!(!lines[0].contains(install), "{lines:#?}");
        std::fs::remove_dir(&drop_in).unwrap();
    }
    are("right again", &case.doctor(&vec![]), &[service_ok]);
}

#[test]
fn the_start_speaks_of_the_record_it_uses() {
    let case = Case::new("inherited");
    let desk = case.desk("desk");
    let state = case.at("state");
    let mut env = with(set(&desk), &[(DB, ""), BEFORE]);
    env.push(("XDG_STATE_HOME", state.clone().into()));
    let said = case.bot(&env);
    assert!(said.lines().any(|l| l.contains(KNOWN)), "{said}");
    assert_eq!(case.rows_of(&state.join("kureha/kureha.db")), [desk]);
    assert_eq!(case.rows(), Vec::<PathBuf>::new());
    // A folder that is not there yet is written, and not called known.
    let later = case.at("outer/later");
    let said = case.bot(&with(set(&later), &[BEFORE]));
    assert_eq!(case.rows(), [later], "{said}");
    assert!(!said.contains(KNOWN), "{said}");
    // With no folder set nothing is said, also when the record knows one.
    let said = case.bot(&with(vec![], &[BEFORE]));
    assert!(!said.contains("調べもの係"), "{said}");
}
