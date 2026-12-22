//! `kureha service install | uninstall`: a systemd user unit that runs this executable's `bot`.
//!
//! The unit reads its settings from `$XDG_CONFIG_HOME/kureha/env` (else `$HOME/.config/...`) and
//! is written to `$XDG_CONFIG_HOME/systemd/user/kureha.service`. Install prints the two
//! `systemctl --user` lines to run; it never runs them.

use crate::Error;
use std::ffi::OsString;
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
