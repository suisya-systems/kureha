//! The model child runs under Landlock: the kernel refuses it the DB, the files named after the
//! DB beside it (SQLite's `-wal`, `-shm` and `-journal`, the backups), the token file, makiba's
//! keys (kureha#272, `src/makiba/keys.rs`, there or made later) and the outside program's folders with
//! all in them (kureha#317, `desk_folder.rs`, which says what stays open), by whatever path it
//! tries. The program hands it the prompt on stdin and reads its answer on stdout, as before. Its network is bounded to the model API host by `netns.rs` (kureha#155).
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
//! runs. When only the outside program's folders stand in the way, the bot starts with no model
//! (`for_bot_or_no_model`).
//!
//! Landlock judges the opening of a file, not a read through a descriptor that is open already. So
//! the child gets none but its stdin, stdout and stderr: not one kureha was started with either
//! (`NoInherited`, kureha#349). The throwaway child takes that step too.
//!
//! `note_desk_folders` writes the outside program's folder into the DB as the first act of a start
//! (kureha#341). It applies nothing.
//!
//! What this does not cover: a host whose kernel has no Landlock (the bot then does not start);
//! a hard link to a protected file someone made elsewhere before the child started; a place
//! the mount table does not show as the same file system (a FUSE re-export, a copy). An entry
//! made later in a folder above a protected file is refused to the child; a file open for
//! writing before the child started would stay writable, but none is handed to it.

use super::desk_folder::{self, DeskFolders, Fault, ForBot};
use super::path_walk::settled;
pub(super) use super::workroot::wait_within;
use super::workroot::{
    NOT_ENFORCED, NOT_IN_TIME, OWN_FOLDER_NOT_WRITABLE, PREPARE_DEADLINE, PROOF_DEADLINE,
    ProofFolders, WRITE_NOT_ENFORCED, WorkRoot, within,
};
use crate::makiba::keys::MakibaKeys;
use crate::{Error, store};

use std::collections::BTreeSet;
use std::ffi::{CString, OsStr, OsString};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;

/// The line startup prints when the isolation could not be applied, in the person's language
/// (Japanese). `{reason}` is what failed.
const CANNOT_ISOLATE: &str = "モデルの子プロセスを隔離（Landlock）できませんでした：{reason}。隔離なしではモデルを起動しないため、kureha bot を起動しません。";
/// The reasons kureha itself names.
const UNAVAILABLE: &str = "このカーネルでは Landlock を使えません（{error}）";
const TOO_OLD: &str = "このカーネルの Landlock は ABI {abi} で、ファイルの切り詰めを止められません（ABI {min} 以上が必要です）";
const NOT_APPLIED: &str = "カーネルが隔離の適用を拒みました";

/// The proof child's exit code when it opened something of the outside program's folders, and no
/// other protected file.
const DESK_OPENED: libc::c_int = 6;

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

/// The base layer and the child's layer, as a child applies them to itself between fork and
/// exec, in this order. The descriptors are the [`ChildIsolation`]'s, which outlives the spawn.
#[derive(Clone, Copy)]
pub(crate) struct Restrict(RawFd, RawFd);

impl Restrict {
    /// Plain system calls, safe after a fork.
    pub(crate) fn apply(self) -> io::Result<()> {
        restrict_self(self.0)?;
        restrict_self(self.1)
    }
}

/// Lets no descriptor but stdin, stdout and stderr outlive a child's exec, whoever opened it
/// (kureha#349). It marks them and closes none: until the exec the child still needs the layers,
/// the bound's pair and the pipe that reports a failed start.
pub(crate) struct NoInherited;

impl NoInherited {
    /// Linux needs nothing made before the fork.
    pub(crate) fn prepare() -> io::Result<NoInherited> {
        Ok(NoInherited)
    }

    /// Run in the child between fork and exec: one plain system call, whatever the limit of open
    /// files is.
    pub(crate) fn apply(&mut self) -> io::Result<()> {
        // SAFETY: integer arguments; it sets a flag of this process's own descriptors.
        let done = unsafe {
            libc::syscall(
                libc::SYS_close_range,
                3u32,
                u32::MAX,
                libc::CLOSE_RANGE_CLOEXEC,
            )
        };
        if done != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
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

    /// The command line that runs `argv` isolated: itself, since the child applies the layers.
    pub(crate) fn command(&self, argv: &[String]) -> io::Result<Vec<String>> {
        Ok(argv.to_vec())
    }

    /// The base layer and the child's layer, to apply between fork and exec.
    pub(crate) fn restrict(&self) -> Option<Restrict> {
        Some(Restrict(self.base.as_raw_fd(), self.layer.as_raw_fd()))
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

/// The ABI `found` of the kernel's Landlock, when the isolation can be built on it; else the
/// reason alone.
fn usable_abi(found: io::Result<i64>) -> io::Result<i64> {
    let abi =
        found.map_err(|e| io::Error::other(UNAVAILABLE.replace("{error}", &e.to_string())))?;
    if abi < MIN_ABI {
        return Err(io::Error::other(
            TOO_OLD
                .replace("{abi}", &abi.to_string())
                .replace("{min}", &MIN_ABI.to_string()),
        ));
    }
    Ok(abi)
}

/// Whether this kernel's Landlock is one the start can isolate the model child with, judged as
/// the start judges it, with its error. It applies and makes nothing.
pub fn landlock_ready() -> Result<(), Error> {
    usable_abi(abi()).map(|_| ()).map_err(cannot_isolate)
}

/// The Landlock base layer the model children are put under, built once at startup, and the
/// work root their own folders are made in.
#[derive(Debug, Clone)]
pub struct Isolation {
    abi: i64,
    ruleset: Arc<OwnedFd>,
    root: Arc<WorkRoot>,
    person_key: Option<PathBuf>,
}

/// What is protected, from which the ruleset is built.
struct Policy {
    abi: i64,
    /// Protected files, by canonical path (each place a mount shows them).
    files: BTreeSet<PathBuf>,
    /// (folder, name prefix): every entry of the folder whose name starts with the prefix.
    prefixes: BTreeSet<(PathBuf, OsString)>,
    /// The outside program's folders (each place a mount shows them): protected with all beneath.
    folders: BTreeSet<PathBuf>,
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
        Isolation::for_paths_and_keys(db, others, &MakibaKeys::default())
    }

    /// The same, with makiba's `keys` protected too, each by its name: a key need not exist. The
    /// throwaway child must fail to open each one that does.
    pub fn for_paths_and_keys(
        db: &Path,
        others: &[PathBuf],
        keys: &MakibaKeys,
    ) -> Result<Isolation, Error> {
        Isolation::built(db, others, keys, DeskFolders::default())
            .map(|(isolation, _)| isolation)
            .map_err(cannot_isolate)
    }

    /// The same, with the outside program's folders protected too, each with all beneath it. Also
    /// gives the paths of the record the rules hold. The error is the reason alone.
    fn built(
        db: &Path,
        others: &[PathBuf],
        keys: &MakibaKeys,
        desk: DeskFolders,
    ) -> io::Result<(Isolation, BTreeSet<PathBuf>)> {
        let (db, others, keys) = (db.to_path_buf(), others.to_vec(), keys.clone());
        let (abi, ruleset, root, person_key, known) = within(PREPARE_DEADLINE, move || {
            let mounts = Mounts::read()?;
            let folders = || desk.resolve(|folder| mounts.shown(folder));
            // First of all: a start that fails below has written the folders down.
            folders()?;
            let abi = usable_abi(abi())?;
            let root = WorkRoot::make()?;
            let ((keys, folders), (ruleset, proof)) = settled(
                || Ok((keys.resolve()?, folders()?)),
                |(keys, folders)| {
                    desk.there()?;
                    let (mut policy, proof) = Policy::new(abi, &db, &others, &mounts)?;
                    policy.add_names(&keys.names, &mounts);
                    policy.add_folders(&folders.folders, &mounts);
                    Ok((policy.ruleset(&root.path)?, proof))
                },
            )?;
            folders.refuse_names_outside(|path| mounts.0.iter().any(|m| m.point == path))?;
            let (key_files, desk_files) = (keys.openable()?, folders.openable()?);
            let unread = (&key_files[..], &desk_files[..]);
            prove_in(abi, &ruleset, &root.path, &proof, unread)?;
            Ok((abi, ruleset, root, keys.person, folders.known))
        })?;
        let isolation = Isolation {
            abi,
            ruleset: Arc::new(ruleset),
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
    /// new ones into the DB. A folder that cannot be protected is an error here.
    pub fn for_bot() -> Result<Isolation, Error> {
        let (db, token) = (store::db_path()?, super::config::token_path()?);
        let cannot = |reason: &str| cannot_isolate(reason);
        desk_folder::for_bot(&db, cannot, |desk| Isolation::of_bot(&db, &token, desk))
    }

    /// What `kureha bot` starts with (kureha#335): the same isolation, or, where the outside
    /// program's folders alone stand in the way, the answer that this run has no model.
    pub fn for_bot_or_no_model() -> Result<ForBot, Error> {
        let (db, token) = (store::db_path()?, super::config::token_path()?);
        let cannot = |reason: &str| cannot_isolate(reason);
        desk_folder::for_bot_or_no_model(
            &db,
            cannot,
            |desk| Isolation::of_bot(&db, &token, desk),
            |without: &Isolation| without.person_key.clone(),
        )
    }

    fn of_bot(
        db: &Path,
        token: &PathBuf,
        desk: DeskFolders,
    ) -> io::Result<(Isolation, BTreeSet<PathBuf>)> {
        let others = std::slice::from_ref(token);
        Isolation::built(db, others, &MakibaKeys::from_env(), desk)
    }

    /// The first act of a start, before any setting that may end it is read: writes the outside
    /// program's folder into the DB (`desk_folder::note`, kureha#341). Gives the lines to say.
    pub fn note_desk_folders() -> Vec<String> {
        desk_folder::note(|| {
            let mounts = Mounts::read()?;
            Ok(move |folder: &Path| mounts.shown(folder))
        })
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
/// outcome. `unread` is makiba's keys and what is in the outside program's folders.
fn prove_in(
    abi: i64,
    base: &OwnedFd,
    root: &Path,
    protected: &[PathBuf],
    unread: (&[PathBuf], &[PathBuf]),
) -> io::Result<()> {
    let folders = ProofFolders::make(root)?;
    let layer = child_layer(abi, folders.own())?;
    prove(
        base,
        &layer,
        protected,
        unread,
        &[folders.sibling().join("x"), folders.outside().join("x")],
        &folders.own().join("x"),
    )
}

/// Applies the base layer and a child layer in a forked child that tries to open each of
/// `protected`, of `keys` and of `desk`, to make each folder of `refused`, and to make (and remove)
/// the folder `own`, and exits: 0 when every open and every refused make was refused and `own` was
/// made, else what went wrong. One of `keys` or `desk` may have gone away since the bot opened it. A
/// child that has not ended by `PROOF_DEADLINE` (a stalled file system) is killed, and the isolation
/// is refused.
fn prove(
    base: &OwnedFd,
    layer: &OwnedFd,
    protected: &[PathBuf],
    (keys, desk): (&[PathBuf], &[PathBuf]),
    refused: &[PathBuf],
    own: &Path,
) -> io::Result<()> {
    let c = |p: &Path| CString::new(p.as_os_str().as_bytes()).map_err(|_| io::Error::other("NUL"));
    let protected = protected
        .iter()
        .map(|p| c(p))
        .collect::<io::Result<Vec<_>>>()?;
    let keys = keys.iter().map(|p| c(p)).collect::<io::Result<Vec<_>>>()?;
    let desk = desk.iter().map(|p| c(p)).collect::<io::Result<Vec<_>>>()?;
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
        crate::service::close_hold_in_child();
        // SAFETY (each block): NUL-terminated paths; a descriptor opened is closed.
        // The error number of an open, 0 when it opened.
        let open_error = |p: &CString| unsafe {
            let f = libc::open(p.as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC);
            if f >= 0 {
                libc::close(f);
                0
            } else {
                *libc::__errno_location()
            }
        };
        let not_opened = |p: &CString| open_error(p) == libc::EACCES;
        let key_not_opened = |p: &CString| matches!(open_error(p), libc::EACCES | libc::ENOENT);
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
            .and_then(|()| NoInherited.apply())
            .is_err()
        {
            2
        } else if !protected.iter().all(not_opened) || !keys.iter().all(key_not_opened) {
            3
        } else if !refused.iter().all(not_made) {
            4
        } else if !made(&own) {
            5
        } else {
            // Last, so that one of these is named only when all else went as it must.
            desk_code(desk.iter().map(open_error))
        };
        // SAFETY: ends the child without running the parent's exit handlers.
        unsafe { libc::_exit(code) };
    }
    let Some(status) = wait_within(pid, PROOF_DEADLINE)? else {
        return Err(io::Error::other(NOT_IN_TIME));
    };
    judge(status)
}

/// What the wait status of the proof's child says.
fn judge(status: libc::c_int) -> io::Result<()> {
    match (libc::WIFEXITED(status), libc::WEXITSTATUS(status)) {
        (true, 0) => Ok(()),
        (true, 2) => Err(io::Error::other(NOT_APPLIED)),
        (true, 3) => Err(io::Error::other(NOT_ENFORCED)),
        (true, 4) => Err(io::Error::other(WRITE_NOT_ENFORCED)),
        (true, 5) => Err(io::Error::other(OWN_FOLDER_NOT_WRITABLE)),
        (true, DESK_OPENED) => Err(Fault::Opened.into()),
        _ => Err(io::Error::other(format!("{NOT_APPLIED} ({status})"))),
    }
}

/// The proof child's exit code when `outcomes`, the error numbers of its opens of what is in the
/// outside program's folders (0: it opened), are all that is left to judge.
fn desk_code(mut outcomes: impl Iterator<Item = libc::c_int>) -> libc::c_int {
    // It runs after a fork: nothing is allocated.
    outcomes
        .find(|e| !matches!(*e, libc::EACCES | libc::ENOENT))
        .map_or(0, |e| if e == 0 { DESK_OPENED } else { 3 })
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
            folders: BTreeSet::new(),
        })
    }

    /// Protects makiba's keys too, there or not: each name and every name that begins with it in
    /// its folder, wherever a mount shows them. The names hold no link: a folder walked under a
    /// link's path would have its entries granted by names no rule knows.
    fn add_names(&mut self, names: &BTreeSet<PathBuf>, mounts: &Mounts) {
        for path in names {
            let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
                continue;
            };
            self.files.extend(mounts.aliases(path));
            for d in mounts.aliases(dir) {
                self.files.extend(mounts.prefixed(&d, name));
                self.prefixes.insert((d, name.to_os_string()));
            }
        }
    }

    /// Protects the outside program's folders too, there or not, each with all beneath it, wherever
    /// a mount shows it, a part of it, or what is mounted in it.
    fn add_folders(&mut self, folders: &BTreeSet<PathBuf>, mounts: &Mounts) {
        for folder in folders {
            self.folders.extend(mounts.shown(folder));
        }
    }

    fn in_a_folder(&self, path: &Path) -> bool {
        self.folders.iter().any(|f| path.starts_with(f))
    }

    fn protected(&self, path: &Path) -> bool {
        self.files.contains(path)
            || self.in_a_folder(path)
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
            .chain(&self.folders)
            .map(|f| f.parent().map(Path::to_path_buf))
            .chain(self.prefixes.iter().map(|(d, _)| Some(d.clone())));
        for dir in targets.flatten() {
            above.extend(dir.ancestors().map(Path::to_path_buf));
        }
        // What lies in a protected folder is not granted, also where a key lies deeper in it.
        for dir in above.iter().filter(|dir| !self.in_a_folder(dir)) {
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

/// Opens `path` itself (not a link's target) for a rule. `None` when it went away meanwhile, or
/// when this user may list its folder but not enter it: it is then granted to nobody.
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
            io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied => Ok(None),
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
fn restrict_self(ruleset: RawFd) -> io::Result<()> {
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

/// Whether no mount has a part in `folder` now, for `kureha folders` (kureha#342).
pub(super) fn no_mount_in(folder: &Path) -> io::Result<bool> {
    Ok(Mounts::read()?.leave_alone(folder))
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

    /// `folder` and every other place a mount shows it, a part of it, or what is mounted in it.
    fn shown(&self, folder: &Path) -> BTreeSet<PathBuf> {
        let mut out = BTreeSet::new();
        let inside = self.0.iter().map(|m| m.point.as_path());
        let inside = inside.filter(|p| p.starts_with(folder));
        for place in std::iter::once(folder).chain(inside) {
            out.extend(self.aliases(place));
            if let Some((home, in_fs)) = self.home_of(place) {
                let same = self.0.iter().filter(|m| m.device == home.device);
                let parts = same.filter(|m| m.root.starts_with(&in_fs));
                out.extend(parts.map(|m| m.point.clone()));
            }
        }
        out
    }

    /// Whether `folder` is shown at its own path alone, with nothing mounted on it, which would hide
    /// what is in it, or in it.
    fn leave_alone(&self, folder: &Path) -> bool {
        self.shown(folder).iter().eq([folder]) && !self.0.iter().any(|m| m.point == folder)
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
    use std::time::{Duration, Instant};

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
    fn a_landlock_too_old_or_not_there_is_refused_with_what_is_needed() {
        let old = usable_abi(Ok(MIN_ABI - 1)).unwrap_err().to_string();
        assert!(old.contains("ABI 2") && old.contains("ABI 3"), "{old}");
        let none = usable_abi(Err(io::Error::from_raw_os_error(libc::ENOSYS)));
        let none = none.unwrap_err().to_string();
        assert!(none.contains("Landlock を使えません"), "{none}");
        assert_eq!(usable_abi(Ok(MIN_ABI)).unwrap(), MIN_ABI);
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
    fn a_folder_is_left_alone_only_when_no_mount_has_a_part_in_it() {
        let mounts = Mounts::parse(
            b"1 0 8:1 / / rw - ext4 /dev/sda rw\n\
              2 1 8:1 /u/whole /srv/w rw - ext4 /dev/sda rw\n\
              3 1 8:1 /u/part/in /srv/p rw - ext4 /dev/sda rw\n\
              4 1 8:2 / /u/holds/disk rw - ext4 /dev/sdb rw\n\
              5 1 8:3 / /u/hidden rw - ext4 /dev/sdc rw\n",
        )
        .unwrap();
        for folder in ["/u/own", "/u/holds/disk/own", "/u/hidden/own"] {
            assert!(mounts.leave_alone(Path::new(folder)), "{folder}");
        }
        for folder in ["/u/whole", "/u/part", "/u/holds", "/u/hidden"] {
            assert!(!mounts.leave_alone(Path::new(folder)), "{folder}");
        }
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
            folders: BTreeSet::new(),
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
    fn a_policy_protects_keys_by_name_also_under_a_mount_and_with_no_folder() {
        // /home is seen at /mnt/h too, and one key is bound on its own.
        let mounts = Mounts::parse(
            b"1 0 8:1 / / rw - ext4 /dev/sda rw\n\
              2 1 8:1 /home /mnt/h rw - ext4 /dev/sda rw\n\
              3 1 8:1 /home/u/keys/person.key /srv/p rw - ext4 /dev/sda rw\n",
        )
        .unwrap();
        let mut policy = Policy::resolved(
            MIN_ABI,
            (Path::new("/var/k"), OsStr::new("k.db")),
            Path::new("/var/k/k.db"),
            &[],
            &mounts,
        )
        .unwrap();
        let names = ["/home/u/keys/person.key", "/home/u/none/such/gate.key"];
        policy.add_names(&names.map(PathBuf::from).into(), &mounts);
        for p in [
            "/home/u/keys/person.key",
            "/home/u/keys/person.key.new",
            "/mnt/h/u/keys/person.key",
            "/srv/p",
            "/home/u/none/such/gate.key",
            "/mnt/h/u/none/such/gate.key",
            "/var/k/k.db-wal",
        ] {
            assert!(policy.protected(Path::new(p)), "{p} is not protected");
        }
        for p in ["/home/u/keys/notes", "/home/u/none", "/srv/other"] {
            assert!(!policy.protected(Path::new(p)), "{p} is protected");
        }
    }

    #[test]
    fn a_policy_protects_a_folder_whole_wherever_a_mount_shows_it_and_no_neighbour() {
        // /home is seen at /mnt/h too, a part of the folder on its own, and the folder holds a
        // mount of something that lies outside it.
        let mounts = Mounts::parse(
            b"1 0 8:1 / / rw - ext4 /dev/sda rw\n\
              2 1 8:1 /home /mnt/h rw - ext4 /dev/sda rw\n\
              3 1 8:1 /home/u/desk/jobs /srv/j rw - ext4 /dev/sda rw\n\
              4 1 8:1 /opt/more /home/u/desk/more rw - ext4 /dev/sda rw\n",
        )
        .unwrap();
        let mut policy = Policy::resolved(
            MIN_ABI,
            (Path::new("/var/k"), OsStr::new("k.db")),
            Path::new("/var/k/k.db"),
            &[],
            &mounts,
        )
        .unwrap();
        // A key of makiba's lies in the folder.
        policy.add_names(&BTreeSet::from(["/home/u/desk/keys/k".into()]), &mounts);
        policy.add_folders(&BTreeSet::from(["/home/u/desk".into()]), &mounts);
        for p in [
            "/home/u/desk",
            "/home/u/desk/key",
            "/home/u/desk/keys",
            "/home/u/desk/keys/beside",
            "/home/u/desk/more/x",
            "/mnt/h/u/desk/key",
            "/srv/j/x",
            "/opt/more/x",
        ] {
            assert!(policy.protected(Path::new(p)), "{p} is not protected");
        }
        for p in ["/home/u/desk-notes", "/home/u", "/srv", "/opt/other"] {
            assert!(!policy.protected(Path::new(p)), "{p} is protected");
        }
        assert!(policy.in_a_folder(Path::new("/home/u/desk/keys")));
        assert!(!policy.in_a_folder(Path::new("/home/u")));
    }

    #[test]
    fn the_person_key_is_held_with_its_folder_alone_and_not_without() {
        let dir = std::env::temp_dir().join(format!("kureha-person-key-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let dir = dir.canonicalize().unwrap();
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

    // kureha#335: only what opens in the outside program's folders, tried after all the others, is a
    // fault of those folders.
    #[test]
    fn a_folder_that_opens_is_named_only_when_every_other_file_was_refused() {
        let code = |outcomes: &[libc::c_int]| desk_code(outcomes.iter().copied());
        assert_eq!(code(&[]), 0);
        assert_eq!(code(&[libc::EACCES, libc::ENOENT]), 0);
        assert_eq!(code(&[libc::EACCES, 0]), DESK_OPENED);
        assert_eq!(code(&[libc::EIO, 0]), 3);
        // An exit code as a wait status holds it.
        let said = |code: libc::c_int| judge(code << 8).map_err(|e| e.to_string());
        let opened = io::Error::from(Fault::Opened).to_string();
        assert_eq!(said(0), Ok(()));
        assert_eq!(said(DESK_OPENED), Err(opened));
        assert_eq!(said(3), Err(NOT_ENFORCED.to_string()));
    }

    #[test]
    fn a_proof_child_that_ends_gives_its_status() {
        let pid = fork_child(|| 3);
        let status = wait_within(pid, Duration::from_secs(5)).unwrap().unwrap();
        assert!(libc::WIFEXITED(status));
        assert_eq!(libc::WEXITSTATUS(status), 3);
    }
}
