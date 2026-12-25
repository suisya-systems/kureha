//! `kureha service install | uninstall`: a systemd user unit that runs this executable's `bot`.
//!
//! The unit reads its settings from `$XDG_CONFIG_HOME/kureha/env` (else `$HOME/.config/...`) and
//! is written to `$XDG_CONFIG_HOME/systemd/user/kureha.service`. Install prints the two
//! `systemctl --user` lines to run; it never runs them.

use crate::Error;
use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};

const UNIT_NAME: &str = "kureha.service";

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
