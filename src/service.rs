//! `kureha service install | uninstall`: a systemd user unit that runs this executable's `bot`.
//!
//! The unit reads its settings from `$XDG_CONFIG_HOME/kureha/env` (else `$HOME/.config/...`) and
//! is written to `$XDG_CONFIG_HOME/systemd/user/kureha.service`. Install prints the two
//! `systemctl --user` lines to run; it never runs them.
//!
//! One `kureha bot` runs on a record (kureha#429). It holds an exclusive `flock` on
//! `<record>.running` beside the record until its process ends, however it ends; a second one
//! ends at its start. The file is not the record itself, since on macOS `flock` and SQLite's own
//! locks act on each other. It begins with the record's name, so a model child is refused it.

use crate::Error;
use std::ffi::OsString;
use std::fs::OpenOptions;
use std::io::{self, IsTerminal};
use std::os::fd::IntoRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::time::Duration;

const UNIT_NAME: &str = "kureha.service";

// The fixed texts of the one bot of a record, in the person's language (Japanese).
const HELD: &str = "同じ記録を使う kureha bot がすでに動いているため、この起動はここで終わります。記録は何も変えていません。DM も送っていません。この起動を使う場合は、先に動いている方を止めてください。";
const UNCHECKED: &str =
    "この記録で kureha bot がすでに動いているかを確かめられないため、起動しません（{reason}）";
const NOT_A_FILE: &str = "KUREHA_DB は、「file:」で始まらないファイルの場所にしてください";

/// The descriptor that holds the record, -1 when this process holds none. It is never closed.
static HOLD: AtomicI32 = AtomicI32::new(-1);
/// Whether this start was refused the record.
static REFUSED: AtomicBool = AtomicBool::new(false);
/// How long a refused start of a service waits before it ends, so that a manager that starts it
/// again does so once a minute, and never gives it up for failing in quick succession.
const WAIT: Duration = Duration::from_secs(60);

fn refused(text: String) -> Error {
    REFUSED.store(true, Ordering::Relaxed);
    Error::Io(io::Error::other(text))
}

fn unchecked(reason: &str) -> Error {
    refused(UNCHECKED.replace("{reason}", reason))
}

/// Refuses a name SQLite reads as something else than the path of a file: a lock beside it would
/// hold no record.
pub(crate) fn plain_file(db: &Path) -> Result<(), Error> {
    if db.as_os_str().as_bytes().starts_with(b"file:") || db.as_os_str() == ":memory:" {
        return Err(unchecked(NOT_A_FILE));
    }
    Ok(())
}

/// The folder `path` is in; the current one for a bare name.
fn folder(path: &Path) -> &Path {
    match path.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir,
        _ => Path::new("."),
    }
}

/// The one path of the file `db` names, there or not yet: its links followed, then its folder's.
pub(crate) fn resolved(db: &Path) -> io::Result<PathBuf> {
    let mut path = db.to_path_buf();
    for _ in 0..40 {
        match std::fs::read_link(&path) {
            Ok(to) => path = folder(&path).join(to),
            // Not a link, or not there.
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::InvalidInput | io::ErrorKind::NotFound
                ) =>
            {
                let name = path.file_name().ok_or(io::ErrorKind::InvalidInput)?;
                return Ok(folder(&path).canonicalize()?.join(name));
            }
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::from_raw_os_error(libc::ELOOP))
}

/// Takes the record `db` for this process's bot, or says why the bot does not start. Its folder
/// must be there. A process that holds a record already takes no other.
pub fn hold_record(db: &Path) -> Result<(), Error> {
    match take_record(db)? {
        true => Ok(()),
        false => Err(refused(HELD.to_string())),
    }
}

/// The same for a command that wants no bot on the record while it works (kureha#342): `false` when
/// another process holds it.
pub(crate) fn take_record(db: &Path) -> Result<bool, Error> {
    plain_file(db)?;
    if HOLD.load(Ordering::Relaxed) >= 0 {
        return Ok(true);
    }
    let mut lock = resolved(db)
        .map_err(|e| unchecked(&format!("{}：{e}", db.display())))?
        .into_os_string();
    lock.push(".running");
    let lock = PathBuf::from(lock);
    let cannot = |e: io::Error| unchecked(&format!("{}：{e}", lock.display()));
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(&lock)
        .map_err(cannot)?;
    match file.try_lock() {
        Ok(()) => {
            HOLD.store(file.into_raw_fd(), Ordering::Relaxed);
            Ok(true)
        }
        Err(std::fs::TryLockError::WouldBlock) => Ok(false),
        Err(std::fs::TryLockError::Error(e)) => Err(cannot(e)),
    }
}

/// Takes the record before a start writes anything into it, and says whether that first write
/// (`Isolation::note_desk_folders`) is to be made. With no folder for the record and none of the
/// outside program's set there is no record to hold and nothing to write: no folder is made, and
/// the record is taken once the settings are judged.
pub fn hold_early() -> Result<bool, Error> {
    let Ok(db) = crate::store::db_path() else {
        // The start says what is missing.
        return Ok(true);
    };
    plain_file(&db)?;
    let desk = std::env::var_os("KUREHA_DESK_DIR").is_some_and(|dir| !dir.is_empty());
    let dir = folder(&db);
    if desk {
        std::fs::create_dir_all(dir).map_err(|e| unchecked(&format!("{}：{e}", dir.display())))?;
    } else if matches!(dir.try_exists(), Ok(false)) {
        return Ok(false);
    }
    hold_record(&db)?;
    Ok(true)
}

/// Lets go of the record in a forked child that runs no other program, which would else keep it
/// held after its parent was killed. Async-signal-safe. Only the Linux isolation forks such a
/// child.
#[cfg(any(not(target_os = "macos"), test))]
pub(crate) fn close_hold_in_child() {
    let fd = HOLD.load(Ordering::Relaxed);
    if fd >= 0 {
        // SAFETY: closes the child's own copy of the descriptor; the parent's still holds.
        unsafe { libc::close(fd) };
    }
}

/// After a refused start of a service (`env_file`: the LaunchAgent's form; else systemd's mark
/// and no terminal), waits before the process ends. It holds and touches nothing meanwhile.
pub fn wait_if_refused(env_file: bool) {
    let service = env_file
        || (std::env::var_os("INVOCATION_ID").is_some() && !std::io::stderr().is_terminal());
    if service && REFUSED.load(Ordering::Relaxed) {
        std::thread::sleep(WAIT);
    }
}

/// The `PATH` systemd gives a user service that sets none (its built-in one).
pub const DEFAULT_PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";

/// Quotes a systemd command or path word when it needs it; `%` is doubled (a specifier).
fn word(p: &Path) -> String {
    let s = p.to_string_lossy().replace('%', "%%");
    if s.chars()
        .any(|c| c.is_whitespace() || c == '"' || c == '\\' || c == '\'')
    {
        format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
    } else {
        s
    }
}

/// The text of the unit for `exe` and the settings file `env_file`.
pub fn unit_text(exe: &Path, env_file: &Path) -> String {
    format!(
        "[Unit]\n\
         Description=kureha: the person's conversation with makiba\n\
         After=network-online.target\n\
         \n\
         [Service]\n\
         ExecStart={} bot\n\
         Restart=on-failure\n\
         EnvironmentFile={}\n\
         \n\
         [Install]\n\
         WantedBy=default.target\n",
        word(exe),
        word(env_file)
    )
}

fn config_home(xdg: Option<OsString>, home: Option<OsString>) -> Result<PathBuf, Error> {
    match (
        xdg.filter(|v| !v.is_empty()),
        home.filter(|v| !v.is_empty()),
    ) {
        (Some(c), _) => Ok(PathBuf::from(c)),
        (None, Some(h)) => Ok(PathBuf::from(h).join(".config")),
        (None, None) => Err(Error::Config(
            "neither XDG_CONFIG_HOME nor HOME is set".into(),
        )),
    }
}

/// The settings file, from the given `XDG_CONFIG_HOME` and `HOME`.
pub fn env_file_in(xdg: Option<OsString>, home: Option<OsString>) -> Result<PathBuf, Error> {
    Ok(config_home(xdg, home)?.join("kureha/env"))
}

/// The unit file, from the given `XDG_CONFIG_HOME` and `HOME`.
pub fn unit_file_in(xdg: Option<OsString>, home: Option<OsString>) -> Result<PathBuf, Error> {
    Ok(config_home(xdg, home)?.join("systemd/user").join(UNIT_NAME))
}

/// The settings file of this process's environment.
pub fn env_file() -> Result<PathBuf, Error> {
    env_file_in(
        std::env::var_os("XDG_CONFIG_HOME"),
        std::env::var_os("HOME"),
    )
}

/// The unit file of this process's environment.
pub fn unit_file() -> Result<PathBuf, Error> {
    unit_file_in(
        std::env::var_os("XDG_CONFIG_HOME"),
        std::env::var_os("HOME"),
    )
}

/// Where a user's systemd looks for units and what is added to them (`systemd.unit(5)`, "User Unit
/// Search Path"), by the settings `get` gives. A setting that is no full path counts as none, and
/// the places of the defaults are there beside those set: systemd may run without the shell's.
pub fn unit_dirs(get: &dyn Fn(&str) -> Option<OsString>) -> Vec<PathBuf> {
    let set = |name: &str| -> Vec<PathBuf> {
        let value = get(name).unwrap_or_default();
        let paths = std::env::split_paths(&value);
        paths.filter(|p| p.is_absolute()).collect()
    };
    let home = set("HOME").into_iter().next();
    let in_home = |below: &str| home.iter().map(|h| h.join(below)).collect::<Vec<_>>();
    let mut runtime = set("XDG_RUNTIME_DIR");
    // SAFETY: getuid takes nothing, writes nothing and cannot fail.
    let uid = unsafe { libc::getuid() };
    runtime.push(PathBuf::from(format!("/run/user/{uid}")));
    let config = [set("XDG_CONFIG_HOME"), in_home(".config")].concat();
    let data = [
        set("XDG_CONFIG_DIRS"),
        set("XDG_DATA_HOME"),
        in_home(".local/share"),
        set("XDG_DATA_DIRS"),
        ["/etc/xdg", "/usr/local/share", "/usr/share"]
            .map(PathBuf::from)
            .to_vec(),
    ]
    .concat();
    let system = ["/etc", "/run", "/usr/local/lib", "/usr/lib", "/lib"].map(PathBuf::from);
    let below = |roots: &[PathBuf], names: &[&str]| -> Vec<PathBuf> {
        let each = |root: &PathBuf| {
            let root = root.join("systemd");
            names.iter().map(|n| root.join(n)).collect::<Vec<_>>()
        };
        roots.iter().flat_map(each).collect()
    };
    let made = [
        "user.control",
        "transient",
        "generator.early",
        "user",
        "generator",
        "generator.late",
    ];
    [
        below(&config, &["user.control", "user"]),
        below(&runtime, &made),
        below(&data, &["user"]),
        below(&system, &["user"]),
    ]
    .concat()
}

/// Whether systemd may run something else than `unit` says, by the settings `get` gives. With
/// `SYSTEMD_UNIT_PATH` set it reads other folders, and that cannot be told.
pub fn changed(unit: &Path, get: &dyn Fn(&str) -> Option<OsString>) -> bool {
    get("SYSTEMD_UNIT_PATH").is_some() || changed_beside(unit, &unit_dirs(get))
}

/// The settings a file for every service may hold and change nothing of kureha's: those of the one
/// some systems come with.
const TIME_LIMITS: [&str; 6] = [
    "TimeoutSec",
    "TimeoutStartSec",
    "TimeoutStopSec",
    "TimeoutAbortSec",
    "TimeoutStartFailureMode",
    "TimeoutStopFailureMode",
];

/// Whether something in `dirs` changes `unit` or stands in its place, or that cannot be told:
/// another `kureha.service`, another name for it (what is added to that one counts too), a
/// `kureha.service.d`, or a file for every service (`service.d`) that sets more than time limits.
pub fn changed_beside(unit: &Path, dirs: &[PathBuf]) -> bool {
    let there = |path: PathBuf| !std::fs::symlink_metadata(path).is_err_and(|e| missing(&e));
    let own = unit.canonicalize().ok();
    let other =
        |path: PathBuf| there(path.clone()) && (own.is_none() || path.canonicalize().ok() != own);
    let more = |text: String| {
        // systemd ends a line at these too, and goes on with one after a backslash.
        text.contains(['\r', '\0', '\\'])
            || text.lines().map(str::trim).any(|line| {
                let key = line.split_once('=').map(|(key, _)| key.trim());
                !(line.is_empty()
                    || line.starts_with(['#', ';'])
                    || line == "[Service]"
                    || key.is_some_and(|key| TIME_LIMITS.contains(&key)))
            })
    };
    let for_all = |dir: PathBuf| match std::fs::read_dir(dir) {
        Ok(files) => files.into_iter().any(|file| {
            file.map_or(true, |file| {
                let path = file.path();
                path.extension().is_some_and(|e| e == "conf")
                    && std::fs::read_to_string(path).map_or(true, more)
            })
        }),
        Err(e) => !missing(&e),
    };
    let alias = |path: PathBuf| {
        let to = std::fs::read_link(&path).ok();
        path.file_name().is_none_or(|name| name != UNIT_NAME)
            && to.is_some_and(|to| {
                to.file_name().is_some_and(|name| name == UNIT_NAME)
                    || (own.is_some() && path.canonicalize().ok() == own)
            })
    };
    let aliased = |dir: &PathBuf| match std::fs::read_dir(dir) {
        Ok(files) => files
            .into_iter()
            .any(|file| file.map_or(true, |file| alias(file.path()))),
        Err(e) => !missing(&e),
    };
    dirs.iter().any(|dir| {
        aliased(dir)
            || other(dir.join(UNIT_NAME))
            || there(dir.join(format!("{UNIT_NAME}.d")))
            || for_all(dir.join("service.d"))
    })
}

fn missing(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
    )
}

/// Whether the host runs systemd: `<run_dir>/system` exists (`/run/systemd` on a host).
pub fn has_systemd(run_dir: &Path) -> bool {
    run_dir.join("system").is_dir()
}

/// Writes the unit and returns what to tell the person. Without systemd (see [`has_systemd`])
/// it writes nothing and fails.
pub fn install(run_dir: &Path, unit: &Path, exe: &Path, env_file: &Path) -> Result<String, Error> {
    if !has_systemd(run_dir) {
        return Err(Error::Config(
            "this host does not run systemd, so there is no user unit to install".into(),
        ));
    }
    if let Some(dir) = unit.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(unit, unit_text(exe, env_file))?;
    Ok(format!(
        "wrote {}\nsettings are read from {}\nrun:\n  systemctl --user daemon-reload\n  systemctl --user enable --now {UNIT_NAME}\n",
        unit.display(),
        env_file.display()
    ))
}

/// Removes the unit file; one that is not there is not an error.
pub fn uninstall(unit: &Path) -> Result<(), Error> {
    match std::fs::remove_file(unit) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use std::time::Instant;

    fn fresh(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("kureha-429-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.canonicalize().unwrap()
    }

    #[test]
    fn a_record_not_there_yet_has_one_path_through_its_links() {
        let dir = fresh("resolve");
        std::fs::create_dir(dir.join("store")).unwrap();
        symlink("store", dir.join("folder")).unwrap();
        symlink("folder/kureha.db", dir.join("dangling")).unwrap();
        let want = dir.join("store/kureha.db");
        for name in ["store/kureha.db", "folder/kureha.db", "dangling"] {
            assert_eq!(resolved(&dir.join(name)).unwrap(), want, "{name}");
        }
        symlink("no-folder/kureha.db", dir.join("nowhere")).unwrap();
        assert!(resolved(&dir.join("nowhere")).is_err());
        symlink("loop", dir.join("loop")).unwrap();
        assert!(resolved(&dir.join("loop")).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_forked_child_that_let_go_keeps_nothing_held() {
        let dir = fresh("fork");
        hold_record(&dir.join("kureha.db")).unwrap();
        let fd = HOLD.load(Ordering::Relaxed);
        let mut ready = [0; 2];
        // SAFETY: two descriptors are written into a live array of two.
        assert_eq!(unsafe { libc::pipe(ready.as_mut_ptr()) }, 0);
        // SAFETY: the child makes only system calls, and ends only when killed.
        let pid = unsafe { libc::fork() };
        assert!(pid >= 0);
        if pid == 0 {
            close_hold_in_child();
            // SAFETY: as above; the byte is a live constant.
            unsafe {
                libc::write(ready[1], b"k".as_ptr().cast(), 1);
                loop {
                    libc::pause();
                }
            }
        }
        let mut byte = 0u8;
        // SAFETY: reads one byte into a live local from a pipe this test made.
        let read = unsafe { libc::read(ready[0], (&raw mut byte).cast(), 1) };
        // The parent lets go, as it does by ending.
        // SAFETY: the descriptor is the one taken above, and no other test takes one.
        unsafe { libc::close(fd) };
        let lock = std::fs::File::open(dir.join("kureha.db.running")).unwrap();
        // A program another test starts holds a copy until it runs: wait for that.
        let end = Instant::now() + Duration::from_secs(30);
        while lock.try_lock().is_err() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(5));
        }
        let free = lock.try_lock().is_ok();
        let mut status = 0;
        // SAFETY: kills and reaps this test's own child, and closes its pipe.
        unsafe {
            libc::kill(pid, libc::SIGKILL);
            libc::waitpid(pid, &mut status, 0);
            libc::close(ready[0]);
            libc::close(ready[1]);
        }
        HOLD.store(-1, Ordering::Relaxed);
        assert_eq!(read, 1);
        assert!(free, "the child kept it held");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
