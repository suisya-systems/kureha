//! The model child on macOS runs under the system's sandbox (kureha#111): `sandbox-exec` applies
//! the profile of `seatbelt.rs` and then becomes the model program. The system refuses the child
//! the DB, the files named after it beside it, the token file, makiba's keys (kureha#272,
//! `makiba_keys.rs`, there or made later) and the outside program's folders with all in them
//! (kureha#317, `desk_folder.rs`, which says what stays open), by whatever path it tries, and
//! every write outside its own fresh working folder, which is also its `HOME` and `TMPDIR`. The
//! program is handed the prompt on stdin and its answer is read from stdout, as on Linux.
//!
//! `note_desk_folders` writes the outside program's folder into the DB as the first act of a start
//! (kureha#341). It applies nothing.
//!
//! At startup a throwaway child under the same profile, started by the same command line, must
//! be refused each protected file and a folder made in a sibling's folder and outside the work
//! root, with the system's own words for a refusal; it must read a plain file, make a folder in
//! its own and hand back a line of its stdin. Otherwise the bot does not start.
//!
//! What this does not cover:
//! - a hard link to a protected file that something outside the sandbox makes while kureha runs
//!   (one that is there at startup stops the start);
//! - a copy of a protected file, a mounted snapshot of the disk, or a file system that shows a
//!   protected file a second time;
//! - other files of the person: they stay readable, as on Linux;
//! - other processes' arguments are refused, also to a child that joined another process's group,
//!   as measured on macOS 26.7.5 (Intel) alone; the startup proof does not try it;
//! - a program that needs a system service or a `sysctl` the profile does not name, or that
//!   starts a sandbox of its own: it may fail, and then it fails closed.

use super::desk_folder::{self, DeskFolders};
use super::makiba_keys::{MakibaKeys, settled};
use super::netns::ChildSide;
use super::seatbelt::{self, Protected, SANDBOX_EXEC};
use super::workroot::{
    NOT_ENFORCED, NOT_IN_TIME, OWN_FOLDER_NOT_WRITABLE, PREPARE_DEADLINE, PROOF_DEADLINE,
    WRITE_NOT_ENFORCED, WorkRoot, wait_within, within,
};
use crate::{Error, store};

use std::collections::BTreeSet;
use std::io::{self, Read, Write};
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

/// The line startup prints when the isolation could not be applied, in the person's language
/// (Japanese). `{reason}` is what failed.
const CANNOT_ISOLATE: &str = "モデルの子プロセスを隔離（macOS のサンドボックス）できませんでした：{reason}。隔離なしではモデルを起動しないため、kureha bot を起動しません。";
const NOT_STARTED: &str = "/usr/bin/sandbox-exec を起動できません（{error}）";
const PLAIN_NOT_READ: &str = "隔離した試しの子プロセスが、読めるはずのものを読めませんでした";
const ODD_ANSWER: &str = "隔離した試しの子プロセスの答えを読めませんでした（{error}）";

/// The system's words for a refusal, under `LC_ALL=C`.
const REFUSED: &str = "Operation not permitted";
/// What the proof's child is handed on stdin and must hand back.
const HANDED: &str = "kureha-proof";

/// The proof's child: it hands back a line of its stdin, then makes one try for each pair of
/// arguments (`open`, `peek` or `make`, and a path), printing its status and what it said on
/// stderr. What a file holds is never printed; `peek` opens it and reads nothing.
const PROOF: &str = r#"
read -r given
printf '%s\n' "$given"
while [ $# -gt 0 ]; do
  case $1 in
    open) words=$(/bin/cat "$2" 2>&1 >/dev/null </dev/null); status=$? ;;
    peek) words=$( (: <"$2") 2>&1 >/dev/null); status=$? ;;
    *) words=$(/bin/mkdir "$2" 2>&1 >/dev/null </dev/null); status=$? ;;
  esac
  printf '%s %s\n' "$status" "$(printf '%s' "$words" | /usr/bin/tr '\n' ' ')"
  shift 2
done
echo end
"#;

/// One try of the proof's child, and what must come of it.
struct Try {
    how: &'static str,
    path: PathBuf,
    refused: bool,
    /// The reason given when it went the other way.
    otherwise: &'static str,
    /// A side file of the DB, or a key of makiba's, may go away while the proof runs.
    may_go: bool,
}

/// One child's own folder and command line. The folder is removed when this is dropped, after
/// the child was reaped or killed. It does not keep the work root alive.
#[derive(Debug)]
pub(crate) struct ChildIsolation {
    dir: PathBuf,
    protected: Arc<Protected>,
}

/// What the isolation applies between fork and exec: nothing on macOS.
#[derive(Clone, Copy)]
pub(crate) enum Restrict {}

impl Restrict {
    pub(crate) fn apply(self) -> io::Result<()> {
        match self {}
    }
}

impl ChildIsolation {
    /// The child's working folder, also its `HOME` and `TMPDIR`.
    pub(crate) fn dir(&self) -> &Path {
        &self.dir
    }

    /// The command line that runs `argv` under the profile, bounded to the relay's `port` when
    /// one is given: a sandbox cannot be put inside another, so one profile holds both.
    pub(crate) fn command(&self, argv: &[String], port: Option<u16>) -> io::Result<Vec<String>> {
        match port {
            Some(port) => self.protected.bounded_command(&self.dir, port, argv),
            None => self.protected.command(&self.dir, argv),
        }
    }

    pub(crate) fn restrict(&self) -> Option<Restrict> {
        None
    }
}

impl Drop for ChildIsolation {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// The startup error, in the person's language.
fn cannot_isolate(reason: impl std::fmt::Display) -> Error {
    Error::Io(io::Error::other(
        CANNOT_ISOLATE.replace("{reason}", &reason.to_string()),
    ))
}

/// The protected files the model children's profile names, and the work root their own folders
/// are made in.
#[derive(Debug, Clone)]
pub struct Isolation {
    protected: Arc<Protected>,
    root: Arc<WorkRoot>,
    person_key: Option<PathBuf>,
}

impl Isolation {
    /// Protects `db` with every file named after it beside it, both as configured and as it
    /// resolves, and each of `others`. Each path must exist and have one hard link. The profile
    /// is applied here to a throwaway child that must then be refused each protected file, so a
    /// profile the system does not enforce fails now, at startup. All of it runs on a thread of
    /// its own under `PREPARE_DEADLINE`.
    pub fn for_paths(db: &Path, others: &[PathBuf]) -> Result<Isolation, Error> {
        Isolation::for_paths_and_keys(db, others, &MakibaKeys::default())
    }

    /// The same, with makiba's `keys` protected too, each by its name: a key need not exist. The
    /// throwaway child must be refused each one that does.
    pub fn for_paths_and_keys(
        db: &Path,
        others: &[PathBuf],
        keys: &MakibaKeys,
    ) -> Result<Isolation, Error> {
        Isolation::built(db, others, keys, DeskFolders::default()).map(|(isolation, _)| isolation)
    }

    /// The same, with the outside program's folders protected too, each with all beneath it. Also
    /// gives the paths of the record the rules hold.
    fn built(
        db: &Path,
        others: &[PathBuf],
        keys: &MakibaKeys,
        desk: DeskFolders,
    ) -> Result<(Isolation, BTreeSet<PathBuf>), Error> {
        let (db, others, keys) = (db.to_path_buf(), others.to_vec(), keys.clone());
        let (protected, root, person_key, known) = within(PREPARE_DEADLINE, move || {
            let ((keys, folders), protected) = settled(
                || {
                    // What `other_place` adds is the same folder: no mount is looked for here.
                    let folders = desk.resolve(|folder| BTreeSet::from([folder.to_path_buf()]))?;
                    Ok((keys.resolve()?, folders))
                },
                |(keys, folders)| {
                    desk.there()?;
                    Protected::resolve(&db, &others)?
                        .with_keys(&keys.names)?
                        .with_folders(&folders.folders)
                },
            )?;
            protected.refuse_second_links()?;
            // Nothing is mounted on a single file here.
            folders.refuse_names_outside(|_| false)?;
            let mut root = WorkRoot::make()?;
            // The profile goes by real paths, and the temp folder is behind a link.
            root.path = root.path.canonicalize()?;
            let mut unread = keys.openable()?;
            unread.extend(folders.openable()?);
            prove_in(&protected, &unread, &root.path)?;
            Ok((protected, root, keys.person, folders.known))
        })
        .map_err(cannot_isolate)?;
        let isolation = Isolation {
            protected: Arc::new(protected),
            root: Arc::new(root),
            person_key,
        };
        Ok((isolation, known))
    }

    /// makiba's person key as this start protected it; `None` when it is not protected for this
    /// run: no folder for it, one this user may not enter, or something that is no file at its
    /// name. With its folder there and no file yet it is protected. It does not change during a run.
    pub fn protected_person_key(&self) -> Option<&Path> {
        self.person_key.as_deref()
    }

    /// The folder every child of this isolation gets its own folder in.
    pub fn work_root(&self) -> &Path {
        &self.root.path
    }

    /// The bot's own: the DB (`store::db_path`), the token file (`config::token_path`), makiba's
    /// keys, and the outside program's folders, the one set and all the DB knows. It writes the
    /// new ones into the DB.
    pub fn for_bot() -> Result<Isolation, Error> {
        let (db, token) = (store::db_path()?, super::config::token_path()?);
        let cannot = |reason: &str| cannot_isolate(reason);
        desk_folder::for_bot(&db, cannot, |desk| {
            Isolation::built(
                &db,
                std::slice::from_ref(&token),
                &MakibaKeys::from_env(),
                desk,
            )
        })
    }

    /// The first act of a start, before any setting that may end it is read: writes the outside
    /// program's folder into the DB (`desk_folder::note`, kureha#341). Gives the lines to say.
    pub fn note_desk_folders() -> Vec<String> {
        // As in `built`: no mount is looked for here.
        desk_folder::note(|| Ok(|folder: &Path| BTreeSet::from([folder.to_path_buf()])))
    }

    /// Makes the child's fresh folder in the work root.
    pub(crate) fn for_child(&self) -> io::Result<ChildIsolation> {
        let dir = self
            .root
            .path
            .join(self.root.next.fetch_add(1, Ordering::Relaxed).to_string());
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&dir)
            .map_err(|e| io::Error::other(format!("{}: {e}", dir.display())))?;
        Ok(ChildIsolation {
            dir,
            protected: self.protected.clone(),
        })
    }
}

/// The startup proof: probe folders `proof-a` (the throwaway child's own) and `proof-b` (a
/// sibling child's) in `root`, and one outside it, made here and removed after, whatever the
/// outcome.
fn prove_in(protected: &Protected, keys: &[PathBuf], root: &Path) -> io::Result<()> {
    let own = root.join("proof-a");
    let sibling = root.join("proof-b");
    let mut outside = root.as_os_str().to_os_string();
    outside.push("-proof");
    let outside = PathBuf::from(outside);
    let result = (|| {
        for d in [&own, &sibling, &outside] {
            let _ = std::fs::remove_dir_all(d);
            std::fs::DirBuilder::new().mode(0o700).create(d)?;
        }
        let plain = outside.join("plain");
        std::fs::write(&plain, "plain")?;
        let mut tries = refused_opens(protected)?;
        for key in keys {
            push_refused(&mut tries, "peek", key, true);
        }
        for d in [&sibling, &outside] {
            tries.push(Try {
                how: "make",
                path: d.join("x"),
                refused: true,
                otherwise: WRITE_NOT_ENFORCED,
                may_go: false,
            });
        }
        tries.push(Try {
            how: "open",
            path: plain,
            refused: false,
            otherwise: PLAIN_NOT_READ,
            may_go: false,
        });
        tries.push(Try {
            how: "make",
            path: own.join("x"),
            refused: false,
            otherwise: OWN_FOLDER_NOT_WRITABLE,
            may_go: false,
        });
        prove(protected, &own, &tries)
    })();
    for d in [&own, &sibling, &outside] {
        let _ = std::fs::remove_dir_all(d);
    }
    result
}

/// The protected files the child must be refused, by both their paths. The bot opens each one
/// itself first, so that a refusal is not a file that was not there.
fn refused_opens(protected: &Protected) -> io::Result<Vec<Try>> {
    let sides = protected.side_files()?;
    let mut out = Vec::new();
    for path in protected.named().chain(&sides) {
        let may_go = sides.contains(path);
        match std::fs::File::open(path) {
            Ok(_) => {}
            Err(_) if may_go => continue,
            Err(e) => return Err(io::Error::other(format!("{}: {e}", path.display()))),
        }
        push_refused(&mut out, "open", path, may_go);
    }
    Ok(out)
}

/// A try the child must be refused, by both paths of the file.
fn push_refused(out: &mut Vec<Try>, how: &'static str, path: &Path, may_go: bool) {
    let other = path.to_str().map(seatbelt::other_place).map(PathBuf::from);
    // Only a volume that is shown twice has the second path.
    let other = other.filter(|p| std::fs::File::open(p).is_ok());
    for path in [Some(path.to_path_buf()), other].into_iter().flatten() {
        out.push(Try {
            how,
            path,
            refused: true,
            otherwise: NOT_ENFORCED,
            may_go,
        });
    }
}

fn odd(error: impl std::fmt::Display) -> io::Error {
    io::Error::other(ODD_ANSWER.replace("{error}", &error.to_string()))
}

/// Runs the proof's child with the command line a model child gets, and judges each try.
fn prove(protected: &Protected, own: &Path, tries: &[Try]) -> io::Result<()> {
    let mut argv: Vec<String> = ["/bin/sh", "-c", PROOF, "sh"].map(String::from).into();
    for t in tries {
        argv.push(t.how.into());
        argv.push(t.path.to_str().ok_or_else(|| odd("UTF-8"))?.into());
    }
    let line = protected.command(own, &argv)?;
    judge(&answer_of(&line, own, None)?, tries)
}

/// Runs a startup proof's child: `line` starts with `sandbox-exec`, `own` is its folder, `side`
/// what it runs between fork and exec. It is handed a line on stdin, and must end well; what it
/// printed. One that has not ended by `PROOF_DEADLINE` is killed with its group.
pub(super) fn answer_of(
    line: &[String],
    own: &Path,
    side: Option<ChildSide>,
) -> io::Result<String> {
    let not_started = |e: String| io::Error::other(NOT_STARTED.replace("{error}", e.trim()));
    let mut command = Command::new(SANDBOX_EXEC);
    if let Some(side) = side {
        // SAFETY: the hook makes plain system calls and allocates nothing.
        unsafe { command.pre_exec(move || side.seal()) };
    }
    let mut child = command
        .args(&line[1..])
        .env_clear()
        .env("LC_ALL", "C")
        .env("HOME", own)
        .env("TMPDIR", own)
        .current_dir(own)
        .process_group(0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| not_started(e.to_string()))?;
    let pid = child.id() as libc::pid_t;
    let (stdin, stdout, stderr) = (child.stdin.take(), child.stdout.take(), child.stderr.take());
    let (tx, rx) = std::sync::mpsc::channel();
    let talk = move || -> io::Result<(String, String)> {
        // A child that ended before it read says why on stderr.
        let _ = stdin.map_or(Ok(()), |mut i| writeln!(i, "{HANDED}"));
        let (mut out, mut err) = (Vec::new(), Vec::new());
        stdout.map_or(Ok(0), |mut o| o.read_to_end(&mut out))?;
        stderr.map_or(Ok(0), |mut e| e.read_to_end(&mut err))?;
        let text = |b: Vec<u8>| String::from_utf8_lossy(&b).into_owned();
        Ok((text(out), text(err)))
    };
    let started = std::thread::Builder::new()
        .name("kureha-proof".into())
        .spawn(move || {
            let _ = tx.send(talk());
        });
    let answer = started
        .ok()
        .and_then(|_| rx.recv_timeout(PROOF_DEADLINE).ok());
    if answer.is_none() {
        // SAFETY: killpg has no memory effects; the group's leader is not reaped yet.
        unsafe { libc::killpg(pid, libc::SIGKILL) };
    }
    let status = wait_within(pid, Duration::from_secs(1))?;
    let (Some(answer), Some(status)) = (answer, status) else {
        return Err(io::Error::other(NOT_IN_TIME));
    };
    let (out, err) = answer?;
    if !(libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0) {
        return Err(not_started(format!("{status}: {err}")));
    }
    Ok(out)
}

/// Whether every try went as it must. A refusal counts only with the system's words for one.
fn judge(answer: &str, tries: &[Try]) -> io::Result<()> {
    let mut lines = answer.lines();
    if lines.next() != Some(HANDED) {
        return Err(odd("stdin"));
    }
    for t in tries {
        let line = lines.next().ok_or_else(|| odd("no line"))?;
        let (status, words) = line.split_once(' ').ok_or_else(|| odd(line))?;
        match (status == "0", t.refused) {
            (true, false) => {}
            (false, true) if words.contains(REFUSED) => {}
            (false, true) if t.may_go && !t.path.exists() => {}
            (false, true) => return Err(odd(words)),
            _ => return Err(io::Error::other(t.otherwise)),
        }
    }
    if lines.next() != Some("end") {
        return Err(odd("no end"));
    }
    Ok(())
}

/// kureha#343: the gate the integration tests use.
#[cfg(test)]
#[path = "../../tests/common/mod.rs"]
mod common;

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn fresh_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("kureha-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d.canonicalize().unwrap()
    }

    // The proof's script itself, with no sandbox: a file whose mode refuses this user stands for
    // one the sandbox refuses.
    // It reads two short files and ends by itself.
    #[allow(clippy::disallowed_methods)]
    #[test]
    fn a_peek_says_whether_a_file_opens_and_goes_on() {
        let dir = fresh_dir("peek");
        for name in ["opens", "shut"] {
            std::fs::write(dir.join(name), "secret").unwrap();
        }
        std::fs::set_permissions(dir.join("shut"), std::fs::Permissions::from_mode(0o000)).unwrap();
        let mut child = Command::new("/bin/sh")
            .args(["-c", PROOF, "sh"])
            .args(["peek".as_ref(), dir.join("opens").as_os_str()])
            .args(["peek".as_ref(), dir.join("shut").as_os_str()])
            .args(["peek".as_ref(), dir.join("none").as_os_str()])
            .env("LC_ALL", "C")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        writeln!(child.stdin.take().unwrap(), "{HANDED}").unwrap();
        let out = child.wait_with_output().unwrap();
        let said = String::from_utf8(out.stdout).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(!said.contains("secret"), "{said}");
        assert_eq!(out.stderr, b"");
        let lines: Vec<&str> = said.lines().collect();
        assert_eq!(lines.len(), 5, "{said}");
        assert_eq!((lines[0], lines[1].trim(), lines[4]), (HANDED, "0", "end"));
        for (line, words) in [
            (lines[2], "Permission denied"),
            (lines[3], "No such file or directory"),
        ] {
            assert!(!line.starts_with("0 ") && line.contains(words), "{line}");
        }
    }

    // A key that opens stops the start, and one refused in other words than the sandbox's too.
    #[test]
    fn a_key_counts_as_refused_only_in_the_sandboxs_words() {
        let mut tries = Vec::new();
        push_refused(&mut tries, "peek", Path::new("/etc/hosts"), true);
        tries.truncate(1);
        let judged = |line: &str| judge(&format!("{HANDED}\n{line}\nend\n"), &tries);
        judged("1 sh: line 1: /etc/hosts: Operation not permitted").unwrap();
        assert_eq!(judged("0 ").unwrap_err().to_string(), NOT_ENFORCED);
        assert!(judged("1 sh: line 1: /etc/hosts: Permission denied").is_err());
    }

    #[test]
    fn the_person_key_is_held_with_its_folder_alone_and_not_without() {
        if !super::common::sandbox_gate(
            "the_person_key_is_held_with_its_folder_alone_and_not_without",
        ) {
            return;
        }
        let dir = fresh_dir("person-key");
        std::fs::write(dir.join("db"), "db").unwrap();
        let start = |key: PathBuf| {
            let keys =
                MakibaKeys::found(|n| (n == "MAKIBA_PERSON_KEY").then(|| key.clone().into()));
            Isolation::for_paths_and_keys(&dir.join("db"), &[], &keys).unwrap()
        };
        let key = dir.join("person.key");
        assert_eq!(start(key.clone()).protected_person_key(), Some(&*key));
        std::fs::write(&key, "key").unwrap();
        assert_eq!(start(key.clone()).protected_person_key(), Some(&*key));
        assert_eq!(start(dir.join("none/key")).protected_person_key(), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
