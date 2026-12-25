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

impl WorkRoot {
    /// `<temp>/kureha-isolated-<pid>-<k>`: a prefix no other folder of kureha's uses, and `k`
    /// counted per process, so two isolations of one process never share a root.
    pub(super) fn make() -> io::Result<WorkRoot> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "{WORK_ROOT_PREFIX}{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let made = |path: &Path| {
            // A leftover of this exact name, from a crashed process whose pid was reused.
            let _ = std::fs::remove_dir_all(path);
            std::fs::DirBuilder::new().mode(0o700).create(path)
        };
        made(&path).map_err(|e| {
            io::Error::other(
                WORK_ROOT_NOT_MADE
                    .replace("{path}", &path.display().to_string())
                    .replace("{error}", &e.to_string()),
            )
        })?;
        Ok(WorkRoot {
            path,
            next: AtomicU64::new(0),
        })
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
