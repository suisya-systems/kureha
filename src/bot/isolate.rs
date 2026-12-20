//! The model child runs under Landlock: the kernel refuses it the DB, the files named after the
//! DB beside it (SQLite's `-wal`, `-shm` and `-journal`, the backups) and the token file, by
//! whatever path it tries. The program hands it the prompt on stdin and reads its answer on
//! stdout, as before. Its network is bounded to the model API host by `netns.rs` (kureha#155).
//!
//! Landlock only grants, so the reading side is the complement of the protected files: every
//! entry of every folder above a protected file is granted reading, except the folders on the
//! way down and the protected files themselves. A bind mount that shows a protected file a
//! second time (from `/proc/self/mountinfo`) is walked the same way. Symbolic links are never
//! granted: one may point at a folder above a protected file; its target is granted on its own
//! path.
//!
//! Writing is granted in one place only (kureha#160): the child's own fresh working folder,
//! which is also its `HOME` and `TMPDIR`, so a model CLI keeps its own state there and it goes
//! with the child. Each child runs under two layers, which the kernel intersects: the base
//! layer, built once (reading as above, every right beneath this isolation's work root, writing
//! `/dev/null`), and a child layer built at its spawn (the writing rights beneath its own folder
//! and on `/dev/null` alone). So a child writes, makes, removes or renames nothing outside its
//! folder: not the person's home, not another child's folder.
//!
//! Landlock ABI 3 or later is required: below it, truncating a file by path is not refused. At
//! startup both layers are applied to a throwaway child that must fail to open each protected
//! file, fail to make an entry in a sibling folder and outside the work root, and make one in
//! its own folder, so layers the kernel will not enforce stop the bot before any model child
//! runs.
//!
//! What this does not cover: a host whose kernel has no Landlock (the bot then does not start);
//! a hard link to a protected file someone made elsewhere before the child started; a place
//! the mount table does not show as the same file system (a FUSE re-export, a copy). An entry
//! made later in a folder above a protected file is refused to the child; a file open for
//! writing before the child started would stay writable, but none is handed to it.

use crate::{Error, store};

use std::collections::BTreeSet;
use std::ffi::{CString, OsStr, OsString};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// The line startup prints when the isolation could not be applied, in the person's language
/// (Japanese). `{reason}` is what failed.
const CANNOT_ISOLATE: &str = "モデルの子プロセスを隔離（Landlock）できませんでした：{reason}。隔離なしではモデルを起動しないため、kureha bot を起動しません。";
/// The reasons kureha itself names.
const UNAVAILABLE: &str = "このカーネルでは Landlock を使えません（{error}）";
const TOO_OLD: &str = "このカーネルの Landlock は ABI {abi} で、ファイルの切り詰めを止められません（ABI {min} 以上が必要です）";
const NOT_APPLIED: &str = "カーネルが隔離の適用を拒みました";
const NOT_ENFORCED: &str = "隔離した試しの子プロセスが、守るべきファイルを開けました";
const NOT_IN_TIME: &str = "隔離を試す子プロセスが時間内に終わりませんでした";
const WORK_ROOT_NOT_MADE: &str =
    "モデルの子プロセスの作業フォルダ {path} を用意できませんでした（{error}）";
const WRITE_NOT_ENFORCED: &str =
    "隔離した試しの子プロセスが、書いてはいけない場所にファイルを作れました";
const OWN_FOLDER_NOT_WRITABLE: &str =
    "隔離した試しの子プロセスが、自分の作業フォルダに書けませんでした";

/// How long the startup proof's child may take.
const PROOF_DEADLINE: Duration = Duration::from_secs(5);
/// How long building and proving the ruleset at startup may take in all.
const PREPARE_DEADLINE: Duration = Duration::from_secs(10);

/// The first ABI that also refuses truncating a file by path.
const MIN_ABI: i64 = 3;

const CREATE_RULESET_VERSION: u32 = 1;
const RULE_PATH_BENEATH: libc::c_int = 1;

const EXECUTE: u64 = 1 << 0;
const WRITE_FILE: u64 = 1 << 1;
const READ_FILE: u64 = 1 << 2;
const READ_DIR: u64 = 1 << 3;
const REMOVE_DIR: u64 = 1 << 4;
const REMOVE_FILE: u64 = 1 << 5;
const MAKE_CHAR: u64 = 1 << 6;
const MAKE_DIR: u64 = 1 << 7;
const MAKE_REG: u64 = 1 << 8;
const MAKE_SOCK: u64 = 1 << 9;
const MAKE_FIFO: u64 = 1 << 10;
const MAKE_BLOCK: u64 = 1 << 11;
const MAKE_SYM: u64 = 1 << 12;
const REFER: u64 = 1 << 13;
const TRUNCATE: u64 = 1 << 14;
const IOCTL_DEV: u64 = 1 << 15;

#[repr(C)]
struct RulesetAttr {
    handled_access_fs: u64,
}

#[repr(C, packed)]
struct PathBeneathAttr {
    allowed_access: u64,
    parent_fd: i32,
}

/// The rights the kernel's Landlock ABI knows: all of them on a folder, and those of a file.
fn rights(abi: i64) -> (u64, u64) {
    let mut all = EXECUTE
        | WRITE_FILE
        | READ_FILE
        | READ_DIR
        | REMOVE_DIR
        | REMOVE_FILE
        | MAKE_CHAR
        | MAKE_DIR
        | MAKE_REG
        | MAKE_SOCK
        | MAKE_FIFO
        | MAKE_BLOCK
        | MAKE_SYM;
    if abi >= 2 {
        all |= REFER;
    }
    if abi >= 3 {
        all |= TRUNCATE;
    }
    if abi >= 5 {
        all |= IOCTL_DEV;
    }
    let file = all & (EXECUTE | WRITE_FILE | READ_FILE | TRUNCATE | IOCTL_DEV);
    (all, file)
}

/// Reading only: on a folder (beneath it), and on a file.
const READ_DIR_RIGHTS: u64 = EXECUTE | READ_FILE | READ_DIR;
const READ_FILE_RIGHTS: u64 = EXECUTE | READ_FILE;

/// Every right of the ABI that is not reading: what a child layer handles.
fn write_rights(abi: i64) -> u64 {
    rights(abi).0 & !READ_DIR_RIGHTS
}

/// Makes a Landlock ruleset that handles `handled`.
fn new_ruleset(handled: u64) -> io::Result<OwnedFd> {
    let attr = RulesetAttr {
        handled_access_fs: handled,
    };
    // SAFETY: the attribute points at a live struct of the size given.
    let fd = unsafe {
        libc::syscall(
            libc::SYS_landlock_create_ruleset,
            &attr as *const RulesetAttr,
            std::mem::size_of::<RulesetAttr>(),
            0u32,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the kernel just returned this descriptor (close-on-exec), owned by no one else.
    Ok(unsafe { OwnedFd::from_raw_fd(fd as RawFd) })
}

/// Adds a rule for the path itself (a folder, or a file such as `/dev/null`).
fn add_path_rule(ruleset: &OwnedFd, path: &Path, rights: u64) -> io::Result<()> {
    let Some((opened, kind)) = open_path(path)? else {
        return Err(io::Error::other(format!("{}: not found", path.display())));
    };
    if matches!(kind, Kind::Link) {
        return Err(io::Error::other(format!(
            "{}: a symbolic link",
            path.display()
        )));
    }
    add_rule(ruleset, &opened, rights)
        .map_err(|e| io::Error::other(format!("{}: {e}", path.display())))
}

/// The layer of one child: the writing rights beneath its own folder, and writing `/dev/null`.
fn child_layer(abi: i64, dir: &Path) -> io::Result<OwnedFd> {
    let ruleset = new_ruleset(write_rights(abi))?;
    add_path_rule(&ruleset, dir, write_rights(abi))?;
    add_path_rule(&ruleset, Path::new("/dev/null"), WRITE_FILE)?;
    Ok(ruleset)
}

/// The folder all of one isolation's children work in, made at startup, removed when the last
/// clone of its isolation goes.
#[derive(Debug)]
struct WorkRoot {
    path: PathBuf,
    next: AtomicU64,
}

impl WorkRoot {
    /// `<temp>/kureha-isolated-<pid>-<k>`: a prefix no other folder of kureha's uses, and `k`
    /// counted per process, so two isolations of one process never share a root.
    fn make() -> io::Result<WorkRoot> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "kureha-isolated-{}-{}",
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

/// One child's own folder and layer. The folder is removed when this is dropped, after the
/// child was reaped or killed. It does not keep the work root alive: the root goes when the
/// last clone of its isolation goes, so an asker that dropped the isolation after its answer
/// does not wait on the runner's cleanup (a child that left a large tree).
#[derive(Debug)]
pub(crate) struct ChildIsolation {
    dir: PathBuf,
    base: Arc<OwnedFd>,
    layer: OwnedFd,
}

impl ChildIsolation {
    /// The child's working folder, also its `HOME` and `TMPDIR`.
    pub(crate) fn dir(&self) -> &Path {
        &self.dir
    }

    /// The base layer and the child's layer, to apply in this order between fork and exec.
    pub(crate) fn layers(&self) -> (RawFd, RawFd) {
        (self.base.as_raw_fd(), self.layer.as_raw_fd())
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

/// The Landlock base layer the model children are put under, built once at startup, and the
/// work root their own folders are made in.
#[derive(Debug, Clone)]
pub struct Isolation {
    abi: i64,
    ruleset: Arc<OwnedFd>,
    root: Arc<WorkRoot>,
}

/// What is protected, from which the ruleset is built.
struct Policy {
    abi: i64,
    /// Protected files, by canonical path (each place a mount shows them).
    files: BTreeSet<PathBuf>,
    /// (folder, name prefix): every entry of the folder whose name starts with the prefix.
    prefixes: BTreeSet<(PathBuf, OsString)>,
}

impl Isolation {
    /// Protects `db` with every file named after it beside it, both as configured (the backups
    /// are named after that path) and as it resolves, and each of `others`. Each path must
    /// exist. The ruleset is built here, once, and applied to a throwaway child that must then
    /// fail to open each protected file, so a policy the kernel does not enforce fails now, at
    /// startup. Every file system step (resolving the paths, reading the mount table, building
    /// and proving) runs on a thread of its own under `PREPARE_DEADLINE`: a stalled file
    /// system makes this fail, not hang.
    pub fn for_paths(db: &Path, others: &[PathBuf]) -> Result<Isolation, Error> {
        let abi =
            abi().map_err(|e| cannot_isolate(UNAVAILABLE.replace("{error}", &e.to_string())))?;
        if abi < MIN_ABI {
            return Err(cannot_isolate(
                TOO_OLD
                    .replace("{abi}", &abi.to_string())
                    .replace("{min}", &MIN_ABI.to_string()),
            ));
        }
        let (db, others) = (db.to_path_buf(), others.to_vec());
        let (ruleset, root) = within(PREPARE_DEADLINE, move || {
            let root = WorkRoot::make()?;
            let mounts = Mounts::read()?;
            let (policy, proof) = Policy::new(abi, &db, &others, &mounts)?;
            let ruleset = policy.ruleset(&root.path)?;
            prove_in(abi, &ruleset, &root.path, &proof)?;
            Ok((ruleset, root))
        })
        .map_err(cannot_isolate)?;
        Ok(Isolation {
            abi,
            ruleset: Arc::new(ruleset),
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

    /// Makes the child's fresh folder in the work root and the layer that lets it write there
    /// alone. The shared base layer is not touched: no folder walk at spawn time, and no grant
    /// a later child would inherit.
    pub(crate) fn for_child(&self) -> io::Result<ChildIsolation> {
        let dir = self
            .root
            .path
            .join(self.root.next.fetch_add(1, Ordering::Relaxed).to_string());
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&dir)
            .map_err(|e| io::Error::other(format!("{}: {e}", dir.display())))?;
        let layer = match child_layer(self.abi, &dir) {
            Ok(layer) => layer,
            Err(e) => {
                let _ = std::fs::remove_dir_all(&dir);
                return Err(e);
            }
        };
        Ok(ChildIsolation {
            dir,
            base: self.ruleset.clone(),
            layer,
        })
    }
}

/// Runs `f` on a thread of its own and waits at most `deadline` for its answer. A thread still
/// running then is left to end by itself; its answer is dropped.
fn within<T: Send + 'static>(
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

/// Adds a path-beneath rule for `opened` with `rights` to `ruleset`.
fn add_rule(ruleset: &OwnedFd, opened: &OwnedFd, rights: u64) -> io::Result<()> {
    let rule = PathBeneathAttr {
        allowed_access: rights,
        parent_fd: opened.as_raw_fd(),
    };
    // SAFETY: the rule points at a live struct; both descriptors are open.
    let r = unsafe {
        libc::syscall(
            libc::SYS_landlock_add_rule,
            ruleset.as_raw_fd(),
            RULE_PATH_BENEATH,
            &rule as *const PathBeneathAttr,
            0u32,
        )
    };
    if r != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// The startup proof: probe folders `proof-a` (the throwaway child's own) and `proof-b` (a
/// sibling child's) in `root`, and one outside it, made here and removed after, whatever the
/// outcome.
fn prove_in(abi: i64, base: &OwnedFd, root: &Path, protected: &[PathBuf]) -> io::Result<()> {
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
        let layer = child_layer(abi, &own)?;
        prove(
            base,
            &layer,
            protected,
            &[sibling.join("x"), outside.join("x")],
            &own.join("x"),
        )
    })();
    for d in [&own, &sibling, &outside] {
        let _ = std::fs::remove_dir_all(d);
    }
    result
}

/// Applies the base layer and a child layer in a forked child that tries to open each of
/// `protected`, to make each folder of `refused`, and to make (and remove) the folder `own`,
/// and exits: 0 when every open and every refused make was refused and `own` was made, else
/// what went wrong. A child that has not ended by `PROOF_DEADLINE` (a stalled file system) is
/// killed, and the isolation is refused.
fn prove(
    base: &OwnedFd,
    layer: &OwnedFd,
    protected: &[PathBuf],
    refused: &[PathBuf],
    own: &Path,
) -> io::Result<()> {
    let c = |p: &Path| CString::new(p.as_os_str().as_bytes()).map_err(|_| io::Error::other("NUL"));
    let protected = protected
        .iter()
        .map(|p| c(p))
        .collect::<io::Result<Vec<_>>>()?;
    let refused = refused
        .iter()
        .map(|p| c(p))
        .collect::<io::Result<Vec<_>>>()?;
    let own = c(own)?;
    let (base, layer) = (base.as_raw_fd(), layer.as_raw_fd());
    // SAFETY: the child makes only system calls on memory made before the fork, and ends with
    // `_exit`; it allocates nothing and takes no lock.
    let pid = unsafe { libc::fork() };
    if pid < 0 {
        return Err(io::Error::last_os_error());
    }
    if pid == 0 {
        // SAFETY (each block): NUL-terminated paths; a descriptor opened is closed.
        let not_opened = |p: &CString| unsafe {
            let f = libc::open(p.as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC);
            if f >= 0 {
                libc::close(f);
                false
            } else {
                *libc::__errno_location() == libc::EACCES
            }
        };
        let not_made = |p: &CString| unsafe {
            if libc::mkdir(p.as_ptr(), 0o700) == 0 {
                libc::rmdir(p.as_ptr());
                false
            } else {
                *libc::__errno_location() == libc::EACCES
            }
        };
        let made = |p: &CString| unsafe {
            libc::mkdir(p.as_ptr(), 0o700) == 0 && libc::rmdir(p.as_ptr()) == 0
        };
        let code = if restrict_self(base)
            .and_then(|()| restrict_self(layer))
            .is_err()
        {
            2
        } else if !protected.iter().all(not_opened) {
            3
        } else if !refused.iter().all(not_made) {
            4
        } else if !made(&own) {
            5
        } else {
            0
        };
        // SAFETY: ends the child without running the parent's exit handlers.
        unsafe { libc::_exit(code) };
    }
    let Some(status) = wait_within(pid, PROOF_DEADLINE)? else {
        return Err(io::Error::other(NOT_IN_TIME));
    };
    match (libc::WIFEXITED(status), libc::WEXITSTATUS(status)) {
        (true, 0) => Ok(()),
        (true, 2) => Err(io::Error::other(NOT_APPLIED)),
        (true, 3) => Err(io::Error::other(NOT_ENFORCED)),
        (true, 4) => Err(io::Error::other(WRITE_NOT_ENFORCED)),
        (true, 5) => Err(io::Error::other(OWN_FOLDER_NOT_WRITABLE)),
        _ => Err(io::Error::other(format!("{NOT_APPLIED} ({status})"))),
    }
}

impl Policy {
    /// The policy for `db` (with every file named after it, beside the configured path and
    /// beside the path it resolves to) and `others`, and the canonical paths the startup proof
    /// opens. A mount that shows a protected file elsewhere, whole folder or single file, is
    /// protected too.
    fn new(
        abi: i64,
        db: &Path,
        others: &[PathBuf],
        mounts: &Mounts,
    ) -> io::Result<(Policy, Vec<PathBuf>)> {
        let canonical = |p: &Path| {
            let p = if p.as_os_str().is_empty() {
                Path::new(".")
            } else {
                p
            };
            p.canonicalize()
                .map_err(|e| io::Error::other(format!("{}: {e}", p.display())))
        };
        let real = canonical(db)?;
        let configured_dir = canonical(db.parent().unwrap_or(Path::new(".")))?;
        let configured_name = db
            .file_name()
            .ok_or_else(|| io::Error::other(format!("{}", db.display())))?;
        let others = others
            .iter()
            .map(|f| canonical(f))
            .collect::<io::Result<Vec<_>>>()?;
        let policy = Policy::resolved(
            abi,
            (&configured_dir, configured_name),
            &real,
            &others,
            mounts,
        )?;
        let mut proof = vec![real];
        proof.extend(others);
        Ok((policy, proof))
    }

    /// The policy from paths already resolved: the folder and name the DB is configured as,
    /// the DB's canonical path, and the other files' canonical paths.
    fn resolved(
        abi: i64,
        configured: (&Path, &OsStr),
        real: &Path,
        others: &[PathBuf],
        mounts: &Mounts,
    ) -> io::Result<Policy> {
        let mut prefixes = BTreeSet::new();
        let mut files = BTreeSet::new();
        let (Some(real_dir), Some(real_name)) = (real.parent(), real.file_name()) else {
            return Err(io::Error::other(format!("{}", real.display())));
        };
        for (dir, name) in [configured, (real_dir, real_name)] {
            for d in mounts.aliases(dir) {
                prefixes.insert((d, name.to_os_string()));
            }
        }
        // Each place the DB file itself shows: a DB that is a single-file mount shows its
        // source too, and the files named after the DB there are protected as well.
        for alias in mounts.aliases(real) {
            if let (Some(dir), Some(name)) = (alias.parent(), alias.file_name()) {
                for d in mounts.aliases(dir) {
                    prefixes.insert((d, name.to_os_string()));
                }
            }
            files.insert(alias);
        }
        // Every mount that shows, on its own, an entry a prefix rule protects (a WAL or backup
        // bound elsewhere under any name), from whichever folder the rule names.
        for (dir, name) in &prefixes {
            files.extend(mounts.prefixed(dir, name));
        }
        for f in others {
            files.extend(mounts.aliases(f));
        }
        Ok(Policy {
            abi,
            files,
            prefixes,
        })
    }

    fn protected(&self, path: &Path) -> bool {
        self.files.contains(path)
            || path
                .parent()
                .zip(path.file_name())
                .is_some_and(|(dir, name)| {
                    self.prefixes
                        .iter()
                        .any(|(d, p)| d == dir && name.as_bytes().starts_with(p.as_bytes()))
                })
    }

    /// Builds the base layer: reading every entry of every folder above a protected file,
    /// except those folders, the protected files and symbolic links; every right beneath the
    /// work root `root`; writing `/dev/null`.
    fn ruleset(&self, root: &Path) -> io::Result<OwnedFd> {
        let all = rights(self.abi).0;
        let ruleset = new_ruleset(all)?;
        add_path_rule(&ruleset, root, all)?;
        add_path_rule(&ruleset, Path::new("/dev/null"), WRITE_FILE)?;

        let mut above: BTreeSet<PathBuf> = BTreeSet::new();
        let targets = self
            .files
            .iter()
            .map(|f| f.parent().map(Path::to_path_buf))
            .chain(self.prefixes.iter().map(|(d, _)| Some(d.clone())));
        for dir in targets.flatten() {
            above.extend(dir.ancestors().map(Path::to_path_buf));
        }
        for dir in &above {
            // A folder that cannot be listed grants nothing beneath it.
            let Ok(entries) = std::fs::read_dir(dir) else {
                continue;
            };
            for entry in entries {
                let Ok(entry) = entry else { continue };
                let path = entry.path();
                if above.contains(&path) || self.protected(&path) {
                    continue;
                }
                let Some(opened) = open_path(&path)? else {
                    continue;
                };
                let rights = match opened.1 {
                    Kind::Dir => READ_DIR_RIGHTS,
                    Kind::Other => READ_FILE_RIGHTS,
                    Kind::Link => continue,
                };
                add_rule(&ruleset, &opened.0, rights)
                    .map_err(|e| io::Error::other(format!("{}: {e}", path.display())))?;
            }
        }
        Ok(ruleset)
    }
}

enum Kind {
    Dir,
    Link,
    Other,
}

/// Opens `path` itself (not a link's target) for a rule. `None` when it went away meanwhile.
fn open_path(path: &Path) -> io::Result<Option<(OwnedFd, Kind)>> {
    let c = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::other(format!("{}: NUL in path", path.display())))?;
    // SAFETY: a NUL-terminated path; the flags open no file content.
    let fd = unsafe {
        libc::open(
            c.as_ptr(),
            libc::O_PATH | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        let e = io::Error::last_os_error();
        return match e.kind() {
            io::ErrorKind::NotFound => Ok(None),
            _ => Err(io::Error::other(format!("{}: {e}", path.display()))),
        };
    }
    // SAFETY: the descriptor was just opened here.
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    // SAFETY: fstat writes into the zeroed struct only.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstat(fd.as_raw_fd(), &mut st) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let kind = match st.st_mode & libc::S_IFMT {
        libc::S_IFDIR => Kind::Dir,
        libc::S_IFLNK => Kind::Link,
        _ => Kind::Other,
    };
    Ok(Some((fd, kind)))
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

/// The kernel's Landlock ABI version; an error when Landlock is not available.
fn abi() -> io::Result<i64> {
    // SAFETY: the version query passes no memory.
    let v = unsafe {
        libc::syscall(
            libc::SYS_landlock_create_ruleset,
            std::ptr::null::<RulesetAttr>(),
            0usize,
            CREATE_RULESET_VERSION,
        )
    };
    if v < 1 {
        return Err(io::Error::last_os_error());
    }
    Ok(v)
}

/// Run in the model child between fork and exec: no new privileges, then the ruleset. Both are
/// plain system calls, safe after a fork.
pub(crate) fn restrict_self(ruleset: RawFd) -> io::Result<()> {
    // SAFETY: plain system calls with integer arguments.
    unsafe {
        if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0 {
            return Err(io::Error::last_os_error());
        }
        if libc::syscall(libc::SYS_landlock_restrict_self, ruleset, 0u32) != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

/// One mount, from `/proc/self/mountinfo`.
struct Mount {
    device: String,
    root: PathBuf,
    point: PathBuf,
}

struct Mounts(Vec<Mount>);

impl Mounts {
    fn read() -> io::Result<Mounts> {
        Mounts::parse(&std::fs::read("/proc/self/mountinfo")?)
    }

    fn parse(text: &[u8]) -> io::Result<Mounts> {
        let mut mounts = Vec::new();
        for line in text.split(|b| *b == b'\n') {
            let fields: Vec<&[u8]> = line.split(|b| *b == b' ').collect();
            if fields.len() < 5 {
                continue;
            }
            mounts.push(Mount {
                device: String::from_utf8_lossy(fields[2]).into_owned(),
                root: unescape(fields[3]),
                point: unescape(fields[4]),
            });
        }
        if mounts.is_empty() {
            return Err(io::Error::other("/proc/self/mountinfo lists no mount"));
        }
        Ok(Mounts(mounts))
    }

    /// The mount that holds `path` (the longest mount point above it, the last such one
    /// listed) and `path` as a path within that mount's file system.
    fn home_of(&self, path: &Path) -> Option<(&Mount, PathBuf)> {
        let home = self
            .0
            .iter()
            .enumerate()
            .filter(|(_, m)| path.starts_with(&m.point))
            .max_by_key(|(i, m)| (m.point.components().count(), *i))
            .map(|(_, m)| m)?;
        let rest = path.strip_prefix(&home.point).ok()?;
        Some((home, home.root.join(rest)))
    }

    /// The mount points of mounts that show, on their own, an entry of `dir` whose name starts
    /// with `prefix` (or something beneath one): a single file bind-mounted elsewhere.
    fn prefixed(&self, dir: &Path, prefix: &OsStr) -> BTreeSet<PathBuf> {
        let mut out = BTreeSet::new();
        let Some((home, dir_in_fs)) = self.home_of(dir) else {
            return out;
        };
        for m in self.0.iter().filter(|m| m.device == home.device) {
            let first = m
                .root
                .strip_prefix(&dir_in_fs)
                .ok()
                .and_then(|rest| rest.components().next());
            if let Some(Component::Normal(name)) = first
                && name.as_bytes().starts_with(prefix.as_bytes())
            {
                out.insert(m.point.clone());
            }
        }
        out
    }

    /// `path` and every other place a mount of the same file system shows it.
    fn aliases(&self, path: &Path) -> BTreeSet<PathBuf> {
        let mut out = BTreeSet::from([path.to_path_buf()]);
        let Some((home, in_fs)) = self.home_of(path) else {
            return out;
        };
        for m in self.0.iter().filter(|m| m.device == home.device) {
            if let Ok(tail) = in_fs.strip_prefix(&m.root) {
                out.insert(clean(&m.point.join(tail)));
            }
        }
        out
    }
}

/// Drops a trailing empty part (`/a/` and `/a` are one path).
fn clean(p: &Path) -> PathBuf {
    p.components()
        .filter(|c| !matches!(c, Component::CurDir))
        .collect()
}

/// Decodes mountinfo's octal escapes (`\040` is a space).
fn unescape(field: &[u8]) -> PathBuf {
    let mut out = Vec::with_capacity(field.len());
    let mut i = 0;
    while i < field.len() {
        if field[i] == b'\\'
            && i + 3 < field.len()
            && field[i + 1..i + 4]
                .iter()
                .all(|b| (b'0'..=b'7').contains(b))
        {
            let v = field[i + 1..i + 4]
                .iter()
                .fold(0u32, |a, b| a * 8 + u32::from(b - b'0'));
            out.push(v as u8);
            i += 4;
        } else {
            out.push(field[i]);
            i += 1;
        }
    }
    PathBuf::from(OsString::from_vec(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Forks a child that runs `f` and exits with what it returns.
    fn fork_child(f: fn() -> i32) -> libc::pid_t {
        // SAFETY: the child makes only system calls and ends with `_exit`.
        let pid = unsafe { libc::fork() };
        assert!(pid >= 0, "fork: {}", io::Error::last_os_error());
        if pid == 0 {
            // SAFETY: ends the child without the parent's exit handlers.
            unsafe { libc::_exit(f()) };
        }
        pid
    }

    #[test]
    fn a_proof_child_that_does_not_end_is_killed_and_reaped() {
        // SAFETY: `pause` waits for a signal; the SIGKILL ends it.
        let pid = fork_child(|| unsafe { libc::pause() });
        let started = Instant::now();
        assert_eq!(wait_within(pid, Duration::from_millis(100)).unwrap(), None);
        assert!(started.elapsed() < Duration::from_secs(2));
        // Reaped: the pid is no longer this process's child.
        let mut status = 0;
        // SAFETY: a wait on a pid that is no longer ours answers ECHILD.
        let r = unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) };
        assert_eq!(r, -1);
        assert_eq!(
            io::Error::last_os_error().raw_os_error(),
            Some(libc::ECHILD)
        );
    }

    /// A mount table with the DB's folder on device 8:1, a single-file bind of the DB and of a
    /// backup, a bind of an unprotected file, a bind of `/home`, and a file of the same path on
    /// another device.
    const MOUNTINFO: &str = "\
1 0 8:1 / / rw - ext4 /dev/sda rw
2 1 8:1 /home/u/.local/state/kureha/kureha.db /srv/x.db rw - ext4 /dev/sda rw
3 1 8:1 /home/u/.local/state/kureha/kureha.db.daily.2026-12-20 /srv/b rw - ext4 /dev/sda rw
4 1 8:1 /home/u/.local/state/kureha/other /srv/o rw - ext4 /dev/sda rw
5 1 8:1 /home /mnt/h rw - ext4 /dev/sda rw
6 1 8:2 /home/u/.local/state/kureha/kureha.db /srv/y rw - ext4 /dev/sdb rw
";

    #[test]
    fn a_protected_file_bind_mounted_on_its_own_is_found() {
        let mounts = Mounts::parse(MOUNTINFO.as_bytes()).unwrap();
        let dir = Path::new("/home/u/.local/state/kureha");
        assert_eq!(
            mounts.prefixed(dir, OsStr::new("kureha.db")),
            BTreeSet::from([PathBuf::from("/srv/b"), PathBuf::from("/srv/x.db")])
        );
        assert_eq!(
            mounts.aliases(dir),
            BTreeSet::from([
                PathBuf::from("/home/u/.local/state/kureha"),
                PathBuf::from("/mnt/h/u/.local/state/kureha"),
            ])
        );
    }

    #[test]
    fn a_policy_protects_a_bind_mounted_db_and_its_folder_path() {
        let mounts = Mounts::parse(MOUNTINFO.as_bytes()).unwrap();
        let policy = Policy {
            abi: MIN_ABI,
            files: mounts.prefixed(
                Path::new("/home/u/.local/state/kureha"),
                OsStr::new("kureha.db"),
            ),
            prefixes: BTreeSet::new(),
        };
        assert!(policy.protected(Path::new("/srv/x.db")));
        assert!(policy.protected(Path::new("/srv/b")));
        assert!(!policy.protected(Path::new("/srv/o")));
        assert!(!policy.protected(Path::new("/srv/y")));
    }

    #[test]
    fn a_db_configured_as_a_single_file_mount_protects_its_source_too() {
        // /srv/x.db is a single-file bind of /home/u/data/kureha.db.
        let mounts = Mounts::parse(
            b"1 0 8:1 / / rw - ext4 /dev/sda rw\n\
              2 1 8:1 /home/u/data/kureha.db /srv/x.db rw - ext4 /dev/sda rw\n",
        )
        .unwrap();
        let policy = Policy::resolved(
            MIN_ABI,
            (Path::new("/srv"), OsStr::new("x.db")),
            Path::new("/srv/x.db"),
            &[],
            &mounts,
        )
        .unwrap();
        for p in [
            "/srv/x.db",
            "/srv/x.db-wal",
            "/srv/x.db.daily.2026-12-20",
            "/home/u/data/kureha.db",
            "/home/u/data/kureha.db-wal",
        ] {
            assert!(policy.protected(Path::new(p)), "{p} is not protected");
        }
        assert!(!policy.protected(Path::new("/home/u/data/notes.txt")));
        assert!(!policy.protected(Path::new("/srv/other")));
    }

    #[test]
    fn a_source_side_backup_bound_under_another_name_is_protected() {
        // /srv/x.db is bound from /home/u/data/kureha.db; that source's backup and WAL are
        // bound on their own under unrelated names, and the source folder is also seen at
        // /mnt/d with its own backup bound from there.
        let mounts = Mounts::parse(
            b"1 0 8:1 / / rw - ext4 /dev/sda rw\n\
              2 1 8:1 /home/u/data/kureha.db /srv/x.db rw - ext4 /dev/sda rw\n\
              3 1 8:1 /home/u/data/kureha.db.daily.2026-12-20 /srv/b rw - ext4 /dev/sda rw\n\
              4 1 8:1 /home/u/data/kureha.db-wal /opt/w rw - ext4 /dev/sda rw\n\
              5 1 8:1 /home/u/data /mnt/d rw - ext4 /dev/sda rw\n\
              6 1 8:1 /home/u/data/notes.txt /srv/n rw - ext4 /dev/sda rw\n",
        )
        .unwrap();
        let policy = Policy::resolved(
            MIN_ABI,
            (Path::new("/srv"), OsStr::new("x.db")),
            Path::new("/srv/x.db"),
            &[],
            &mounts,
        )
        .unwrap();
        for p in [
            "/srv/b",
            "/opt/w",
            "/mnt/d/kureha.db",
            "/mnt/d/kureha.db.daily.2026-12-20",
        ] {
            assert!(policy.protected(Path::new(p)), "{p} is not protected");
        }
        assert!(!policy.protected(Path::new("/srv/n")));
        assert!(!policy.protected(Path::new("/mnt/d/notes.txt")));
    }

    #[test]
    fn a_preparation_that_stalls_fails_by_its_deadline() {
        let started = Instant::now();
        let err = within(Duration::from_millis(100), || {
            std::thread::sleep(Duration::from_secs(3));
            Ok(())
        })
        .unwrap_err();
        assert!(started.elapsed() < Duration::from_secs(2));
        assert_eq!(err.to_string(), NOT_IN_TIME);
    }

    #[test]
    fn a_proof_child_that_ends_gives_its_status() {
        let pid = fork_child(|| 3);
        let status = wait_within(pid, Duration::from_secs(5)).unwrap().unwrap();
        assert!(libc::WIFEXITED(status));
        assert_eq!(libc::WEXITSTATUS(status), 3);
    }
}
