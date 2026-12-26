//! What the isolation of the model children needs on every system: the folder their own folders
//! are made in, the waits under a deadline, and the reasons both systems give in the person's
//! language (Japanese). The Linux isolation is `isolate.rs`, the macOS one `isolate_macos.rs`.

use std::io;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

pub(super) const NOT_ENFORCED: &str = "隔離した試しの子プロセスが、守るべきファイルを開けました";
pub(super) const NOT_IN_TIME: &str = "隔離を試す子プロセスが時間内に終わりませんでした";
const WORK_ROOT_NOT_MADE: &str =
    "モデルの子プロセスの作業フォルダ {path} を用意できませんでした（{error}）";
pub(super) const WRITE_NOT_ENFORCED: &str =
    "隔離した試しの子プロセスが、書いてはいけない場所にファイルを作れました";
pub(super) const OWN_FOLDER_NOT_WRITABLE: &str =
    "隔離した試しの子プロセスが、自分の作業フォルダに書けませんでした";

/// How the name of every work root begins, and of the folders the startup proof makes beside it.
pub(super) const WORK_ROOT_PREFIX: &str = "kureha-isolated-";

/// How long the startup proof's child may take.
pub(super) const PROOF_DEADLINE: Duration = Duration::from_secs(5);
/// How long building and proving the isolation at startup may take in all.
pub(super) const PREPARE_DEADLINE: Duration = Duration::from_secs(10);

/// The folder all of one isolation's children work in, made at startup, removed when the last
/// clone of its isolation goes.
#[derive(Debug)]
pub(super) struct WorkRoot {
    pub(super) path: PathBuf,
    pub(super) next: AtomicU64,
}

/// The number of the next work root of this process.
static NEXT_ROOT: AtomicU64 = AtomicU64::new(0);

/// How many names in a row may be taken before a folder is given up.
const NAMES_TRIED: usize = 1000;

/// What `make` makes with the first number from `next` on whose name is free. kureha never empties
/// a place to make a folder there: it may hold the person's files, the outside program's among them
/// (kureha#335).
pub(super) fn first_free<T>(
    next: &AtomicU64,
    mut make: impl FnMut(u64) -> io::Result<T>,
) -> io::Result<T> {
    for _ in 1..NAMES_TRIED {
        match make(next.fetch_add(1, Ordering::Relaxed)) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            made => return made,
        }
    }
    make(next.fetch_add(1, Ordering::Relaxed))
}

impl WorkRoot {
    /// `<temp>/kureha-isolated-<pid>-<k>`: a prefix no other folder of kureha's uses, and `k`
    /// counted per process, so two isolations of one process never share a root. The place of the
    /// proof's folder beside it is free too.
    pub(super) fn make() -> io::Result<WorkRoot> {
        let path = first_free(&NEXT_ROOT, |k| {
            let name = format!("{WORK_ROOT_PREFIX}{}-{k}", std::process::id());
            let path = std::env::temp_dir().join(name);
            if std::fs::symlink_metadata(beside(&path)).is_ok() {
                return Err(io::ErrorKind::AlreadyExists.into());
            }
            let made = std::fs::DirBuilder::new().mode(0o700).create(&path);
            made.map(|()| path.clone()).map_err(|e| match e.kind() {
                io::ErrorKind::AlreadyExists => e,
                _ => io::Error::other(
                    WORK_ROOT_NOT_MADE
                        .replace("{path}", &path.display().to_string())
                        .replace("{error}", &e.to_string()),
                ),
            })
        })?;
        Ok(WorkRoot {
            path,
            next: AtomicU64::new(0),
        })
    }
}

/// Where the startup proof makes its folder outside `root`.
fn beside(root: &Path) -> PathBuf {
    let mut path = root.as_os_str().to_os_string();
    path.push("-proof");
    PathBuf::from(path)
}

/// The startup proof's folders, removed when this goes, whatever the outcome.
#[derive(Debug)]
pub(super) struct ProofFolders {
    /// The throwaway child's own, a sibling child's, and one outside the root. Each only once it
    /// was made here.
    made: Vec<PathBuf>,
}

impl ProofFolders {
    /// `proof-a`, `proof-b` in `root` and one beside it. One that is there already is an error, and
    /// stays as it is.
    pub(super) fn make(root: &Path) -> io::Result<ProofFolders> {
        let mut folders = ProofFolders { made: Vec::new() };
        for path in [root.join("proof-a"), root.join("proof-b"), beside(root)] {
            std::fs::DirBuilder::new().mode(0o700).create(&path)?;
            folders.made.push(path);
        }
        Ok(folders)
    }

    pub(super) fn own(&self) -> &Path {
        &self.made[0]
    }

    pub(super) fn sibling(&self) -> &Path {
        &self.made[1]
    }

    pub(super) fn outside(&self) -> &Path {
        &self.made[2]
    }
}

impl Drop for ProofFolders {
    fn drop(&mut self) {
        for path in &self.made {
            let _ = std::fs::remove_dir_all(path);
        }
    }
}

impl Drop for WorkRoot {
    /// Removes the root with whatever children's folders are left in it. A runner removing its
    /// child's folder at the same moment can make one pass fail; the next pass finds less.
    fn drop(&mut self) {
        for _ in 0..3 {
            match std::fs::remove_dir_all(&self.path) {
                Ok(()) => return,
                Err(e) if e.kind() == io::ErrorKind::NotFound => return,
                Err(_) => continue,
            }
        }
    }
}

/// Runs `f` on a thread of its own and waits at most `deadline` for its answer. A thread still
/// running then is left to end by itself; its answer is dropped.
pub(super) fn within<T: Send + 'static>(
    deadline: Duration,
    f: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> io::Result<T> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("kureha-isolate".into())
        .spawn(move || {
            let _ = tx.send(f());
        })?;
    rx.recv_timeout(deadline)
        .unwrap_or_else(|_| Err(io::Error::other(NOT_IN_TIME)))
}

/// Waits for the child `pid` until `deadline`: its wait status, or `None` when it had not
/// ended by then. Then it is sent SIGKILL and reaped, waiting at most one more second for that.
/// A child stuck where SIGKILL cannot end it (an uninterruptible file system wait) is left
/// unreaped rather than waited for.
pub(super) fn wait_within(pid: libc::pid_t, deadline: Duration) -> io::Result<Option<libc::c_int>> {
    let poll = |status: &mut libc::c_int| -> io::Result<bool> {
        loop {
            // SAFETY: polls the caller's own child, into a local.
            let r = unsafe { libc::waitpid(pid, status, libc::WNOHANG) };
            if r == pid {
                return Ok(true);
            }
            if r == 0 {
                return Ok(false);
            }
            let e = io::Error::last_os_error();
            if e.kind() != io::ErrorKind::Interrupted {
                return Err(e);
            }
        }
    };
    let mut status = 0;
    let end = Instant::now() + deadline;
    while Instant::now() < end {
        if poll(&mut status)? {
            return Ok(Some(status));
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    if poll(&mut status)? {
        return Ok(Some(status));
    }
    // SAFETY: the child is not reaped yet (the last poll said so), so `pid` is still its own.
    unsafe { libc::kill(pid, libc::SIGKILL) };
    let reap_end = Instant::now() + Duration::from_secs(1);
    while Instant::now() < reap_end && !poll(&mut status)? {
        std::thread::sleep(Duration::from_millis(5));
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder of the person's at a name the root, or the proof's folder beside it, would take
    /// keeps its files, and the root gets another name.
    #[test]
    fn a_folder_at_the_next_names_is_left_whole() {
        // Other tests of this process may take a few numbers meanwhile.
        let next = NEXT_ROOT.load(Ordering::Relaxed);
        let at = |k: u64| {
            let end = if k.is_multiple_of(2) { "" } else { "-proof" };
            let pid = std::process::id();
            std::env::temp_dir().join(format!("{WORK_ROOT_PREFIX}{pid}-{}{end}", next + k))
        };
        let mine: Vec<PathBuf> = (0..20)
            .map(at)
            .filter(|dir| std::fs::create_dir(dir).is_ok())
            .collect();
        for dir in &mine {
            std::fs::write(dir.join("key"), "secret").unwrap();
        }
        let root = WorkRoot::make();
        let made = root.as_ref().ok().map(|root| root.path.clone());
        let proof = made.as_ref().map(|path| ProofFolders::make(path).unwrap());
        let there = proof
            .as_ref()
            .map(|p| p.outside().is_dir())
            .unwrap_or(false);
        // One that is there is not taken for the proof's own, nor removed.
        let again = made.as_ref().map(|path| ProofFolders::make(path).is_err());
        let kept = proof.as_ref().map(|p| p.own().is_dir()).unwrap_or(false);
        drop((proof, root));
        let left: Vec<String> = mine
            .iter()
            .map(|dir| std::fs::read_to_string(dir.join("key")).unwrap_or_default())
            .collect();
        for dir in &mine {
            let _ = std::fs::remove_dir_all(dir);
        }
        assert!(!left.is_empty() && left.iter().all(|key| key == "secret"));
        let made = made.unwrap();
        assert!(!mine.contains(&made) && !mine.contains(&beside(&made)));
        assert!(there && kept && again.unwrap());
        assert!(!made.exists() && !beside(&made).exists());
    }
}
