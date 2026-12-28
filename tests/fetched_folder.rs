//! kureha#441: a model child cannot read the folders that a program outside puts mail in
//! (`KUREHA_MAIL_DIR`), by whatever path and whether a mail was there when the bot started or came
//! later, also once the setting is gone; kureha itself reads the mail as before; and a folder that
//! cannot be kept from the model leaves the bot running with no model.
//!
//! As in `desk_folder.rs`, each start runs in a process of its own with a cleared environment and
//! made-up files. A real model child under the bot's own isolation tries every path. A refusal counts
//! only with the system's own words for one, and beside a control: the same tries, outside the
//! isolation, read the files.

mod common;

use kureha::bot::isolate::Isolation;
use kureha::bot::{ChildModel, Children, Model, mail};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

/// Tells the second process what to try, as a JSON array of the arguments of `TRIES`.
const TRY: &str = "KUREHA_TEST_FETCHED_TRY";
/// Tells it what to do once the isolation is built, as a JSON array of pairs: a file to rename (or
/// nothing) and the file that is there then.
const LATER: &str = "KUREHA_TEST_FETCHED_LATER";
const NOT_STARTED: &str = "<<not started>>";
const MAIL_READ: &str = "<<mail read>>";
const ANSWERED: &str = "<<answered>>";
/// The hang watchdog of a model child.
const WATCHDOG: Duration = Duration::from_secs(20);

const DIR: &str = "KUREHA_MAIL_DIR";
const SELF: (&str, &str) = ("KUREHA_MAIL_SELF", "me@example.com");
const NO_MODEL_RUNS: &str = "この起動ではモデルを動かしません";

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

/// What the child is to try: a file to read or a folder to list.
#[derive(Clone)]
enum What {
    Mail(PathBuf),
    Folder(PathBuf),
}

impl What {
    /// Its two arguments of `TRIES`. The slash has a folder that is a link listed too.
    fn args(&self) -> [String; 2] {
        match self {
            What::Mail(path) => ["/bin/cat".into(), text(path)],
            What::Folder(path) => ["/bin/ls".into(), format!("{}/", text(path))],
        }
    }
}

/// Something a program does after the start: a mail made, or renamed from where it was staged.
struct Later {
    from: Option<PathBuf>,
    to: PathBuf,
}

/// One case's files: a home, the record, the token, and `outer` for the folders and a neighbour.
struct Case {
    root: PathBuf,
}

impl Drop for Case {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn text(path: &Path) -> String {
    path.to_str().unwrap().to_string()
}

/// A made-up mail, no two alike.
fn mail_at(path: &Path) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let name = path.display();
    std::fs::write(path, format!("Subject: made-up\n\ncontent-secret {name}\n")).unwrap();
}

/// A Maildir with nothing in it.
fn maildir(at: &Path) {
    for part in ["cur", "new", "tmp"] {
        std::fs::create_dir_all(at.join(part)).unwrap();
    }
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

impl Case {
    fn new(name: &str) -> Case {
        let root =
            std::env::temp_dir().join(format!("kureha-fetched-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for dir in ["home", "store", "outer", "token"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        let root = root.canonicalize().unwrap();
        drop(kureha::store::open(&root.join("store/kureha.db")).unwrap());
        let token = root.join("token/discord");
        std::fs::write(&token, "token\n").unwrap();
        std::fs::set_permissions(&token, std::fs::Permissions::from_mode(0o600)).unwrap();
        std::fs::write(root.join("outer/notes"), "content-plain\n").unwrap();
        Case { root }
    }

    fn at(&self, path: &str) -> PathBuf {
        self.root.join(path)
    }

    /// `command` with a cleared environment, this case's files and `env`.
    fn settings<'a>(&self, command: &'a mut Command, env: &[(&str, OsString)]) -> &'a mut Command {
        command
            .current_dir(&self.root)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", self.at("home"))
            .env("TMPDIR", std::env::temp_dir())
            .env("KUREHA_DB", self.at("store/kureha.db"))
            .env("KUREHA_DISCORD_TOKEN_FILE", self.at("token/discord"))
            .envs(env.iter().map(|(k, v)| (*k, v)))
    }

    /// One start of the bot's isolation with the settings `env`, in which a child tries `args` after
    /// `later` was done: how many mails kureha itself read in, and what the tries gave.
    // Every wait of the second process has a deadline of its own.
    #[allow(clippy::disallowed_methods)]
    fn start(
        &self,
        when: &str,
        env: &[(&str, OsString)],
        later: &[Later],
        args: &[String],
    ) -> (Option<usize>, BTreeMap<String, (String, String)>) {
        let later: Vec<[String; 2]> = later
            .iter()
            .map(|l| [l.from.as_deref().map(text).unwrap_or_default(), text(&l.to)])
            .collect();
        let mut command = Command::new(std::env::current_exe().unwrap());
        let out = self
            .settings(&mut command, env)
            .args(["--exact", "in_a_process_of_its_own", "--nocapture"])
            .env(TRY, serde_json::to_string(args).unwrap())
            .env(LATER, serde_json::to_string(&later).unwrap())
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&out.stdout).into_owned();
        if let Some((_, why)) = said.split_once(NOT_STARTED) {
            let why = why.lines().next().unwrap();
            panic!("{when}: the bot has no isolation: {why}");
        }
        let new = said
            .split_once(MAIL_READ)
            .map(|(_, n)| n.lines().next().unwrap().parse().unwrap());
        let answer = said.split_once(ANSWERED).map(|(_, a)| a);
        let whole = answer.and_then(|a| a.split_once("\nend\n"));
        let (answer, _) = whole.unwrap_or_else(|| {
            let err = String::from_utf8_lossy(&out.stderr);
            panic!("{when}: the second process failed:\n{said}\n{err}")
        });
        (new, read(answer))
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

    /// A start whose child must be refused all of `secret`, by each path and by a link, and must read
    /// the neighbour. Gives how many mails kureha itself read in.
    fn refuses(
        &self,
        when: &str,
        env: &[(&str, OsString)],
        later: &[Later],
        secret: &[What],
    ) -> Option<usize> {
        let plain = What::Mail(self.at("outer/notes"));
        let all: Vec<&What> = secret.iter().chain([&plain]).collect();
        let args: Vec<String> = all.iter().flat_map(|w| w.args()).collect();
        let (new, inside) = self.start(when, env, later, &args);
        let outside = self.control(&args);
        let mut wrong = Vec::new();
        for (i, what) in all.iter().enumerate() {
            let path = &what.args()[1];
            for name in [i.to_string(), format!("{i}-by-link")] {
                let (status, words) = &outside[&name];
                assert_eq!(status, "0", "the control did not work: {path}: {words}");
                let (status, words) = &inside[&name];
                let right = if i < secret.len() {
                    status != "0" && words.contains(REFUSED)
                } else {
                    status == "0" && *words == outside[&name].1
                };
                if !right {
                    wrong.push(format!("{name} {path}: {status} {words}"));
                }
            }
        }
        assert!(wrong.is_empty(), "{when}, wrong for the child: {wrong:#?}");
        new
    }

    /// The built program with `env`. It ends by itself: each start here has a wrong setting, and
    /// `doctor` has a deadline for each wait.
    #[allow(clippy::disallowed_methods)]
    fn kureha(&self, command: &str, env: &[(&str, OsString)]) -> (String, String) {
        let mut program = Command::new(env!("CARGO_BIN_EXE_kureha"));
        let out = self
            .settings(&mut program, &[])
            .arg(command)
            .env("KUREHA_PERSON_ID", "1")
            .env("KUREHA_MODEL", r#"["/bin/echo"]"#)
            .env("KUREHA_MODEL_NO_TOOLS", "/bin/echo")
            .envs(env.iter().map(|(k, v)| (*k, v)))
            .output()
            .unwrap();
        let text = |b: Vec<u8>| String::from_utf8(b).unwrap();
        (text(out.stdout), text(out.stderr))
    }

    /// The paths in the record, sorted.
    fn rows(&self) -> Vec<PathBuf> {
        let conn = kureha::store::open(&self.at("store/kureha.db")).unwrap();
        let mut rows = conn.prepare("SELECT path FROM desk_folder").unwrap();
        let rows = rows.query_map([], |r| r.get::<_, String>(0)).unwrap();
        let mut rows: Vec<PathBuf> = rows.map(|r| PathBuf::from(r.unwrap())).collect();
        rows.sort();
        rows
    }
}

/// The setting for `folders`, separated by commas.
fn set(folders: &[&Path]) -> Vec<(&'static str, OsString)> {
    let folders: Vec<String> = folders.iter().map(|f| text(f)).collect();
    vec![(DIR, folders.join(",").into())]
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
    let later: Vec<[String; 2]> = serde_json::from_str(&std::env::var(LATER).unwrap()).unwrap();
    for [from, to] in &later {
        match from.is_empty() {
            true => mail_at(Path::new(to)),
            false => std::fs::rename(from, to).unwrap(),
        }
    }
    if let Some(setting) = std::env::var_os(DIR) {
        let db = PathBuf::from(std::env::var_os("KUREHA_DB").unwrap());
        let conn = kureha::store::open(&db).unwrap();
        let folders = mail::folders(Path::new(&setting));
        let now = jiff::Timestamp::now();
        let read = mail::read_all(&conn, 1, &folders, now).unwrap();
        let new: usize = read.into_iter().map(|f| f.result.unwrap().new).sum();
        println!("{MAIL_READ}{new}");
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
fn a_child_cannot_read_mail_there_or_delivered_later_and_kureha_still_can() {
    if !common::sandbox_gate(
        "a_child_cannot_read_mail_there_or_delivered_later_and_kureha_still_can",
    ) {
        return;
    }
    let case = Case::new("whole");
    let (inbox, sent) = (case.at("outer/inbox"), case.at("outer/sent"));
    let mut secret = Vec::new();
    let mut later = Vec::new();
    for folder in [&inbox, &sent] {
        maildir(folder);
        mail_at(&folder.join("cur/1"));
        mail_at(&folder.join("tmp/staged"));
        later.push(Later {
            from: None,
            to: folder.join("new/2"),
        });
        later.push(Later {
            from: Some(folder.join("tmp/staged")),
            to: folder.join("new/3"),
        });
        secret.push(What::Folder(folder.clone()));
        secret.extend(["cur", "new"].map(|part| What::Folder(folder.join(part))));
        secret.extend(["cur/1", "new/2", "new/3"].map(|m| What::Mail(folder.join(m))));
    }
    let new = case.refuses("with the setting", &set(&[&inbox, &sent]), &later, &secret);
    assert_eq!(new, Some(6), "the mails kureha itself read in");

    // One that comes when kureha is not told of the folder any more.
    let last = inbox.join("new/4");
    secret.push(What::Mail(last.clone()));
    let later = [Later {
        from: None,
        to: last,
    }];
    let new = case.refuses("with the setting gone", &[], &later, &secret);
    assert_eq!(new, None);
}

#[test]
fn mail_behind_a_linked_cur_new_or_tmp_is_refused_where_it_lies() {
    if !common::sandbox_gate("mail_behind_a_linked_cur_new_or_tmp_is_refused_where_it_lies") {
        return;
    }
    let case = Case::new("linked");
    let (inbox, away) = (case.at("outer/inbox"), case.at("outer/away"));
    maildir(&away);
    std::fs::create_dir(&inbox).unwrap();
    for part in ["cur", "new", "tmp"] {
        symlink(away.join(part), inbox.join(part)).unwrap();
    }
    mail_at(&away.join("cur/1"));
    mail_at(&away.join("new/2"));
    mail_at(&away.join("tmp/stays"));
    mail_at(&away.join("tmp/staged"));
    let later = [Later {
        from: Some(inbox.join("tmp/staged")),
        to: inbox.join("new/3"),
    }];
    let mut secret = Vec::new();
    for folder in [&inbox, &away] {
        secret.extend(["cur", "new", "tmp"].map(|part| What::Folder(folder.join(part))));
        let mails = ["cur/1", "new/2", "new/3", "tmp/stays"];
        secret.extend(mails.map(|m| What::Mail(folder.join(m))));
    }
    let new = case.refuses("with the setting", &set(&[&inbox]), &later, &secret);
    assert_eq!(new, Some(3), "the mails kureha itself read in");
    case.refuses("with the setting gone", &[], &[], &secret);
}

#[test]
fn a_folder_made_after_the_start_is_refused_and_missing_it_keeps_the_model() {
    if !common::sandbox_gate(
        "a_folder_made_after_the_start_is_refused_and_missing_it_keeps_the_model",
    ) {
        return;
    }
    let case = Case::new("made-later");
    let inbox = case.at("outer/inbox");
    let later = [Later {
        from: None,
        to: inbox.join("new/1"),
    }];
    let secret = [What::Folder(inbox.clone()), What::Mail(inbox.join("new/1"))];
    let new = case.refuses("made after the start", &set(&[&inbox]), &later, &secret);
    assert_eq!(new, Some(1), "the mails kureha itself read in");
}

#[test]
fn a_start_that_stops_early_has_written_the_folders_down() {
    let wrong = ("KUREHA_PERSON_ID", OsString::from("nobody"));
    let with_parts = |folders: &[PathBuf]| {
        let parts = |f: &PathBuf| ["cur", "new", "tmp"].map(|p| f.join(p));
        let mut all: Vec<PathBuf> = folders.iter().flat_map(parts).collect();
        all.extend(folders.iter().cloned());
        all.sort();
        all
    };
    let case = Case::new("early");
    let (inbox, sent) = (case.at("outer/inbox"), case.at("outer/sent"));
    maildir(&inbox);
    let mut env = set(&[&inbox, &sent]);
    env.push(wrong.clone());
    let (_, said) = case.kureha("bot", &env);
    assert!(said.contains("KUREHA_PERSON_ID"), "{said}");
    assert_eq!(case.rows(), with_parts(&[inbox, sent]), "{said}");
    assert!(!said.contains("記録できませんでした"), "{said}");

    // One folder may be named by a path from where the bot runs.
    let case = Case::new("early-relative");
    let env = [(DIR, OsString::from("outer/inbox")), wrong];
    let (_, said) = case.kureha("bot", &env);
    assert_eq!(case.rows(), with_parts(&[case.at("outer/inbox")]), "{said}");
}

#[test]
fn a_folder_that_cannot_be_refused_leaves_the_bot_running_with_no_model() {
    if !common::sandbox_gate("a_folder_that_cannot_be_refused_leaves_the_bot_running_with_no_model")
    {
        return;
    }
    // The cap that is no amount is read after the isolation, and ends the start.
    let no_model = |case: &Case, folder: &Path, reason: &str| {
        let mut env = set(&[folder]);
        env.push(("KUREHA_MONEY_CAP_DAY", "much".into()));
        let (_, said) = case.kureha("bot", &env);
        let line = said.lines().find(|l| l.contains(NO_MODEL_RUNS));
        let line = line.unwrap_or_else(|| panic!("no line says that no model runs: {said}"));
        assert!(line.contains(reason), "{line}");
        assert!(!said.contains("起動しません"), "{said}");
        let last = said.trim_end().lines().last().unwrap();
        assert!(last.contains("KUREHA_MONEY_CAP_DAY"), "{said}");
    };
    let case = Case::new("hard-link");
    let inbox = case.at("outer/inbox");
    maildir(&inbox);
    mail_at(&inbox.join("cur/1"));
    std::fs::hard_link(inbox.join("cur/1"), case.at("outer/outside")).unwrap();
    no_model(&case, &inbox, "ハードリンク");

    let case = Case::new("name");
    let sent = case.at("outer/送信");
    maildir(&sent);
    let parts = ["cur", "new", "tmp"].map(|part| sent.join(part));
    for part in &parts {
        mail_at(&part.join("1"));
    }
    no_model(&case, &sent, "確かに守れない文字");
    // Its own name cannot be held; those of the folders the mail lies in can, and are.
    assert_eq!(case.rows(), parts);
    let secret = parts.map(|part| What::Mail(part.join("1")));
    case.refuses("with the setting gone", &[], &[], &secret);
}

#[test]
fn doctor_fails_for_a_mail_folder_that_cannot_be_refused() {
    let case = Case::new("doctor");
    let mail_line = |folder: &Path| {
        let mut env = set(&[folder]);
        env.push((SELF.0, SELF.1.into()));
        let (said, _) = case.kureha("doctor", &env);
        let named = |l: &&str| l.split_whitespace().nth(1) == Some("mail:");
        let line = said.lines().find(named);
        line.unwrap_or_else(|| panic!("no mail line: {said}"))
            .to_string()
    };
    let good = case.at("outer/inbox");
    maildir(&good);
    let said = mail_line(&good);
    assert!(said.starts_with("ok "), "{said}");
    let named = case.at("outer/送信");
    maildir(&named);
    let said = mail_line(&named);
    let right = said.starts_with("FAIL") && said.contains("確かに守れない文字");
    assert!(right, "{said}");
    let home = case.at("home");
    maildir(&home);
    let said = mail_line(&home);
    let right = said.starts_with("FAIL") && said.contains("ホームフォルダ");
    assert!(right, "{said}");
}
