//! The model child on macOS runs under the system's sandbox (kureha#111): `sandbox-exec` applies
//! the profile of `seatbelt.rs` and then becomes the model program. The system refuses the child
//! the DB, the files named after it beside it and the token file, by whatever path it tries, and
//! every write outside its own fresh working folder, which is also its `HOME` and `TMPDIR`. The
//! program is handed the prompt on stdin and its answer is read from stdout, as on Linux.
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

use super::netns::ChildSide;
use super::seatbelt::{self, Protected, SANDBOX_EXEC};
use super::workroot::{
    NOT_ENFORCED, NOT_IN_TIME, OWN_FOLDER_NOT_WRITABLE, PREPARE_DEADLINE, PROOF_DEADLINE,
    WRITE_NOT_ENFORCED, WorkRoot, wait_within, within,
};
use crate::{Error, store};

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
/// arguments (`open` or `make`, and a path), printing its status and what it said on stderr.
/// What a file holds is never printed.
const PROOF: &str = r#"
read -r given
printf '%s\n' "$given"
while [ $# -gt 0 ]; do
  case $1 in
    open) words=$(/bin/cat "$2" 2>&1 >/dev/null </dev/null); status=$? ;;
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
    /// A side file of the DB may go away while the proof runs.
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
}

impl Isolation {
    /// Protects `db` with every file named after it beside it, both as configured and as it
    /// resolves, and each of `others`. Each path must exist and have one hard link. The profile
    /// is applied here to a throwaway child that must then be refused each protected file, so a
    /// profile the system does not enforce fails now, at startup. All of it runs on a thread of
    /// its own under `PREPARE_DEADLINE`.
    pub fn for_paths(db: &Path, others: &[PathBuf]) -> Result<Isolation, Error> {
        let (db, others) = (db.to_path_buf(), others.to_vec());
        let (protected, root) = within(PREPARE_DEADLINE, move || {
            let protected = Protected::resolve(&db, &others)?;
            protected.refuse_second_links()?;
            let mut root = WorkRoot::make()?;
            // The profile goes by real paths, and the temp folder is behind a link.
            root.path = root.path.canonicalize()?;
            prove_in(&protected, &root.path)?;
            Ok((protected, root))
        })
        .map_err(cannot_isolate)?;
        Ok(Isolation {
            protected: Arc::new(protected),
            root: Arc::new(root),
        })
    }

    /// The folder every child of this isolation gets its own folder in.
    pub fn work_root(&self) -> &Path {
        &self.root.path
    }

    /// The bot's own: the DB (`store::db_path`) and the token file (`config::token_path`).
    pub fn for_bot() -> Result<Isolation, Error> {
        Isolation::for_paths(&store::db_path()?, &[super::config::token_path()?])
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
fn prove_in(protected: &Protected, root: &Path) -> io::Result<()> {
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
        let other = path.to_str().map(seatbelt::other_place).map(PathBuf::from);
        // Only a volume that is shown twice has the second path.
        let other = other.filter(|p| std::fs::File::open(p).is_ok());
        for path in [Some(path.clone()), other].into_iter().flatten() {
            out.push(Try {
                how: "open",
                path,
                refused: true,
                otherwise: NOT_ENFORCED,
                may_go,
            });
        }
    }
    Ok(out)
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
