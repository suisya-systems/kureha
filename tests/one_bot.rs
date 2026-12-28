//! kureha#429: one `kureha bot` runs on a record. A second one ends at its start, changes nothing
//! and says so. The built program; every start here ends before the isolation and before Discord.
//! A bot is held running by a token file that is a FIFO: it waits there until it is written.

use kureha::store;
use std::collections::BTreeMap;
use std::ffi::CString;
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

const HELD: &str = "kureha: 同じ記録を使う kureha bot がすでに動いているため、この起動はここで終わります。記録は何も変えていません。DM も送っていません。この起動を使う場合は、先に動いている方を止めてください。";
const UNCHECKED: &str =
    "kureha: この記録で kureha bot がすでに動いているかを確かめられないため、起動しません（";
const NOT_A_FILE: &str = "KUREHA_DB は、「file:」で始まらないファイルの場所にしてください";
/// What a start that got past the record says here: there is no token file.
const NO_TOKEN: &str = "token file";
/// Only hangs are caught by it: no case passes or fails by how long anything takes.
const WATCHDOG: Duration = Duration::from_secs(60);

struct Case(PathBuf);

/// A started bot, killed when the case lets go of it.
struct Running {
    child: Child,
    /// The writing end of its token FIFO: while it is open and empty the bot waits.
    token: Option<File>,
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Running {
    fn running(&mut self) -> bool {
        self.child.try_wait().unwrap().is_none()
    }

    /// Waits for the end; returns what it said.
    fn ended(&mut self) -> (bool, String) {
        let end = Instant::now() + WATCHDOG;
        let status = loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                break status;
            }
            assert!(Instant::now() < end, "watchdog: the bot did not end");
            std::thread::sleep(Duration::from_millis(10));
        };
        let mut said = String::new();
        let mut stderr = self.child.stderr.take().unwrap();
        stderr.read_to_string(&mut said).unwrap();
        (status.success(), said)
    }
}

impl Case {
    fn new(name: &str) -> Case {
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("one-bot-{name}"));
        if let Ok(entries) = std::fs::read_dir(dir.join("store")) {
            for entry in entries.flatten() {
                let _ = std::fs::set_permissions(entry.path(), mode(0o600));
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("home")).unwrap();
        std::fs::create_dir_all(dir.join("desk")).unwrap();
        Case(dir.canonicalize().unwrap())
    }

    fn at(&self, path: &str) -> PathBuf {
        self.0.join(path)
    }

    fn db(&self) -> PathBuf {
        self.at("store/kureha.db")
    }

    /// The record, made as a bot would have left it.
    fn record(&self) {
        std::fs::create_dir_all(self.at("store")).unwrap();
        drop(store::open(&self.db()).unwrap());
    }

    fn command(&self, db: &str, token: &Path) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_kureha"));
        command
            .env_clear()
            .current_dir(&self.0)
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", self.at("home"))
            .env("TMPDIR", std::env::temp_dir())
            .env("KUREHA_DB", db)
            .env("KUREHA_PERSON_ID", "1")
            .env("KUREHA_MODEL", r#"["/bin/echo"]"#)
            .env("KUREHA_MODEL_NO_TOOLS", "/bin/echo")
            .env("KUREHA_DISCORD_TOKEN_FILE", token)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        command
    }

    fn spawn(mut command: Command) -> Running {
        Running {
            child: command.spawn().unwrap(),
            token: None,
        }
    }

    /// Starts `kureha bot` on `db` and returns once it reads its token: it runs from then on.
    fn held(&self, db: &str, name: &str) -> Running {
        let fifo = self.at(name);
        let path = CString::new(fifo.as_os_str().as_bytes()).unwrap();
        // SAFETY: a NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
        let mut command = self.command(db, &fifo);
        command.arg("bot");
        let mut running = Case::spawn(command);
        let end = Instant::now() + WATCHDOG;
        loop {
            // Opens only once the bot has opened it to read.
            let opened = OpenOptions::new()
                .write(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(&fifo);
            if let Ok(writer) = opened {
                running.token = Some(writer);
                return running;
            }
            if !running.running() {
                panic!("it ended before its token: {}", running.ended().1);
            }
            assert!(Instant::now() < end, "watchdog: no token was read");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// `kureha bot` on `db` with `env`, without a token file: what it said when it ended.
    fn start(&self, db: &str, env: &[(&str, &Path)]) -> String {
        let mut command = self.command(db, &self.at("no-token"));
        command.arg("bot").envs(env.iter().copied());
        let (ok, said) = Case::spawn(command).ended();
        assert!(!ok, "the bot started: {said}");
        said
    }

    /// Every file of the record's folder with its bytes; `None` for one that does not read.
    fn files(&self) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
        let entries = std::fs::read_dir(self.at("store")).unwrap();
        entries
            .map(|e| e.unwrap().path())
            .map(|p| (p.clone(), std::fs::read(&p).ok()))
            .collect()
    }
}

fn mode(mode: u32) -> std::fs::Permissions {
    std::fs::Permissions::from_mode(mode)
}

fn said_is(said: &str, line: &str) {
    assert_eq!(said.lines().collect::<Vec<_>>(), [line]);
}

#[test]
fn a_second_bot_ends_and_changes_nothing_and_a_start_after_a_kill_goes_on() {
    let case = Case::new("second");
    case.record();
    let db = case.db().display().to_string();
    let first = case.held(&db, "token");

    // The other commands go on working beside it.
    let mut forget = case.command(&db, &case.at("no-token"));
    forget.args(["forget", "--before", "2030-01-01T00:00:00Z"]);
    let (ok, said) = Case::spawn(forget).ended();
    assert!(ok, "{said}");

    // A record a start would migrate, and copy before it does.
    let conn = store::open(&case.db()).unwrap();
    conn.pragma_update(None, "user_version", store::SCHEMA_VERSION - 1)
        .unwrap();
    drop(conn);
    let before = case.files();

    let desk = case.at("desk");
    let env: &[(&str, &Path)] = &[("KUREHA_DESK_DIR", &desk)];
    symlink(case.db(), case.at("link.db")).unwrap();
    let link = case.at("link.db").display().to_string();
    for name in [db.as_str(), link.as_str()] {
        said_is(&case.start(name, env), HELD);
        assert_eq!(case.files(), before, "{name}");
    }
    let mut bare = case.command("kureha.db", &case.at("no-token"));
    bare.arg("bot").current_dir(case.at("store"));
    let (ok, said) = Case::spawn(bare).ended();
    assert!(!ok);
    said_is(&said, HELD);
    assert_eq!(case.files(), before, "a bare name");

    // Killed: the next start goes on, with no step by hand.
    drop(first);
    let said = case.start(&db, &[]);
    assert!(said.contains(NO_TOKEN) && !said.contains(HELD), "{said}");
}

#[test]
fn a_start_that_cannot_check_ends_and_changes_nothing() {
    let case = Case::new("unchecked");
    case.record();
    let lock = case.at("store/kureha.db.running");
    std::fs::write(&lock, "").unwrap();
    std::fs::set_permissions(&lock, mode(0o000)).unwrap();
    let before = case.files();
    let desk = case.at("desk");
    let said = case.start(
        &case.db().display().to_string(),
        &[("KUREHA_DESK_DIR", &desk)],
    );
    assert!(
        said.starts_with(UNCHECKED) && said.contains("kureha.db.running："),
        "{said}"
    );
    assert_eq!(said.lines().count(), 1, "{said}");
    assert_eq!(case.files(), before);
}

#[test]
fn a_record_named_as_no_plain_file_is_refused_and_nothing_is_made() {
    let case = Case::new("uri");
    std::fs::create_dir(case.at("store")).unwrap();
    for name in ["file:record.db", ":memory:", "file:/nowhere/record.db"] {
        let mut command = case.command(name, &case.at("no-token"));
        command.arg("bot").current_dir(case.at("store"));
        let (ok, said) = Case::spawn(command).ended();
        assert!(!ok);
        said_is(&said, &format!("{UNCHECKED}{NOT_A_FILE}）"));
        assert_eq!(case.files(), BTreeMap::new(), "{name}");
    }
}

#[test]
fn of_two_first_starts_the_one_without_the_record_ends() {
    let case = Case::new("first");
    let db = case.db().display().to_string();
    // It begins with no folder for the record, so it has nothing to hold yet.
    let mut late = case.held(&db, "late-token");
    assert!(!case.at("store").exists(), "a folder was made");
    case.record();
    let _first = case.held(&db, "token");
    said_is(&case.start(&db, &[]), HELD);
    let before = case.files();

    let mut token = late.token.take().unwrap();
    token.write_all(b"not-a-token\n").unwrap();
    drop(token);
    let (ok, said) = late.ended();
    assert!(!ok);
    said_is(&said, HELD);
    assert_eq!(case.files(), before);
}

#[test]
fn a_refused_service_start_says_so_and_waits() {
    let case = Case::new("service");
    case.record();
    let db = case.db().display().to_string();
    let _first = case.held(&db, "token");
    let mut command = case.command(&db, &case.at("no-token"));
    // As systemd starts it: its mark, and a standard error that is no terminal.
    command.arg("bot").env("INVOCATION_ID", "1");
    let mut second = Case::spawn(command);
    let stderr = second.child.stderr.take().unwrap();
    let (sent, line) = mpsc::channel();
    std::thread::spawn(move || {
        let mut line = String::new();
        let _ = BufReader::new(stderr).read_line(&mut line);
        let _ = sent.send(line);
    });
    let line = line.recv_timeout(WATCHDOG).expect("watchdog: nothing said");
    assert_eq!(line.trim_end(), HELD);
    assert!(second.running(), "it did not wait");
}

#[cfg(target_os = "macos")]
#[test]
fn a_refused_launchd_start_says_so_in_its_log_and_waits() {
    let case = Case::new("launchd");
    case.record();
    let db = case.db().display().to_string();
    let _first = case.held(&db, "token");
    let env_file = case.at("env");
    let settings = format!(
        "KUREHA_DB={db}\nKUREHA_PERSON_ID=1\nKUREHA_MODEL='[\"/bin/echo\"]'\n\
         KUREHA_MODEL_NO_TOOLS=/bin/echo\nKUREHA_DISCORD_TOKEN_FILE={}\n",
        case.at("no-token").display()
    );
    std::fs::write(&env_file, settings).unwrap();
    let mut command = case.command(&db, &case.at("no-token"));
    command.args(["bot", "--env-file"]).arg(&env_file);
    let mut second = Case::spawn(command);
    let log = kureha::launchd::log_file_in(Some(case.at("home").into())).unwrap();
    let end = Instant::now() + WATCHDOG;
    loop {
        let said = std::fs::read_to_string(&log).unwrap_or_default();
        if said.lines().any(|line| line == HELD) {
            break;
        }
        assert!(second.running(), "it ended: {said}");
        assert!(Instant::now() < end, "watchdog: not in the log: {said}");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(second.running(), "it did not wait");
}
