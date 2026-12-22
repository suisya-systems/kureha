//! The text of the macOS sandbox profile a model child runs under (kureha#111), the paths it
//! protects, and the command line that starts a program under it. `isolate_macos.rs` runs it.
//! This module is built on every system, so that a Linux CI tests the text.
//!
//! The profile denies by default. It allows reading, except the protected files; writing the
//! child's own folder and `/dev/null`; and no network, but for the one rule of the network's bound
//! (kureha#221) in its marked place, when the child has one: TCP over IPv4 to one port of
//! `localhost`, the relay's door (`netns_macos.rs`).
//!
//! Measured on macOS 26.7.5 (Intel, 2026-12-22): a rule's operation counts before its filter.
//! `(deny file* ...)` beside `(allow file-read*)` refuses no read, while
//! `(deny file-read* file-write* ...)` does. So the deny of the protected files names exactly
//! the file operations that are allowed elsewhere, and it stands last. launchd starts a job for
//! a sandboxed program only where the profile grants `job-creation`: this one does not.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

/// The program that applies a profile and then becomes the program it is given.
pub const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";

/// Where macOS shows the files of `/Users`, `/private` and the like a second time.
const DATA_VOLUME: &str = "/System/Volumes/Data";

const PATH_NOT_TAKEN: &str = "パス {path} はサンドボックスの規則に渡せません";
const SECOND_LINK: &str = "{path} にはハードリンクが {n} 個あり、別の名前から読めてしまいます。余分なリンクを消してください";

/// Everything before the network's rules. `process-info*`: a deny with no filter after the allow
/// refuses every process outside the sandbox and leaves the child its own (measured as above).
const BASE: &str = r#"(version 1)
(deny default)
(allow file-read*)
(allow file-write* (subpath (param "OWN")) (literal "/dev/null"))
(allow process-exec)
(allow process-fork)
(allow signal (target same-sandbox))
(allow process-info* (target same-sandbox))
(deny process-info*)
(allow sysctl-read
  (sysctl-name-prefix "hw.") (sysctl-name-prefix "machdep.") (sysctl-name-prefix "kern.os")
  (sysctl-name "kern.argmax") (sysctl-name "kern.hostname") (sysctl-name "kern.maxfilesperproc")
  (sysctl-name "kern.ngroups") (sysctl-name "kern.secure_kernel") (sysctl-name "kern.usrstack64")
  (sysctl-name "kern.version") (sysctl-name "kern.boottime") (sysctl-name "vm.loadavg")
  (sysctl-name "sysctl.proc_translated"))
(allow mach-lookup (global-name "com.apple.system.opendirectoryd.libinfo"))
"#;

/// The one place for the rules of the network's bound.
const NETWORK: &str = "; the network's rules go here (kureha#221): none, so no network at all\n";

/// What goes there for a bounded child. `tcp4` and not `tcp`, which would also let the child
/// reach the port on `::1` (measured as above).
fn network_to(port: u16) -> String {
    format!(
        "; the network's rules go here (kureha#221): the relay's door alone\n(allow network-outbound (remote tcp4 \"localhost:{port}\"))\n"
    )
}

/// The command line that runs `argv` under the profile bounded to `port`, with no protected
/// file: the proof of the network's bound (`netns_macos.rs`). `own` is the child's folder.
pub fn bound_alone(own: &Path, port: u16, argv: &[String]) -> io::Result<Vec<String>> {
    let own = ("OWN".to_string(), text(own)?.to_string());
    let profile = format!("{BASE}{}", network_to(port));
    Ok(line_of(profile, [own], argv))
}

/// `sandbox-exec` with a profile and its parameters, then `argv`.
fn line_of(
    profile: String,
    params: impl IntoIterator<Item = (String, String)>,
    argv: &[String],
) -> Vec<String> {
    let mut line = vec![SANDBOX_EXEC.to_string(), "-p".into(), profile];
    for (name, value) in params {
        line.push("-D".into());
        line.push(format!("{name}={value}"));
    }
    line.push("--".into());
    line.extend_from_slice(argv);
    line
}

/// The protected files, by the paths they resolve to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Protected {
    /// The DB as configured (its folder resolved) and as it resolves. Every file whose path
    /// begins with one is protected: the DB, `-wal`, `-shm`, `-journal`, the backups.
    dbs: Vec<PathBuf>,
    /// Each other file.
    files: Vec<PathBuf>,
}

impl Protected {
    /// Resolves `db` and `others`; each must exist. A path the profile cannot be given (not
    /// UTF-8, or with a control character) is refused.
    pub fn resolve(db: &Path, others: &[PathBuf]) -> io::Result<Protected> {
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
        let name = db
            .file_name()
            .ok_or_else(|| io::Error::other(format!("{}", db.display())))?;
        let configured = canonical(db.parent().unwrap_or(Path::new(".")))?.join(name);
        let mut dbs = vec![real];
        if !dbs.contains(&configured) {
            dbs.push(configured);
        }
        let files = others
            .iter()
            .map(|f| canonical(f))
            .collect::<io::Result<Vec<_>>>()?;
        for p in dbs.iter().chain(&files) {
            text(p)?;
        }
        Ok(Protected { dbs, files })
    }

    /// The paths that must exist: the DB as it resolves, and each other file.
    pub fn named(&self) -> impl Iterator<Item = &PathBuf> {
        self.dbs.first().into_iter().chain(&self.files)
    }

    /// The regular files there are now whose names begin with the DB's, in the DB's folders
    /// (letter case ignored, as the system's file names do), without the DB itself.
    pub fn side_files(&self) -> io::Result<BTreeSet<PathBuf>> {
        let mut found = BTreeSet::new();
        for db in &self.dbs {
            let (Some(dir), Some(name)) = (db.parent(), db.file_name()) else {
                continue;
            };
            let lower = |s: &OsStr| s.to_string_lossy().to_lowercase();
            let name = lower(name);
            let shown = |e: io::Error| io::Error::other(format!("{}: {e}", dir.display()));
            for entry in std::fs::read_dir(dir).map_err(shown)? {
                let entry = entry.map_err(shown)?;
                let path = entry.path();
                if lower(&entry.file_name()).starts_with(&name)
                    && !self.dbs.contains(&path)
                    && std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_file())
                {
                    found.insert(path);
                }
            }
        }
        Ok(found)
    }

    /// Refuses a protected file that has a second name: the profile goes by path, and another
    /// hard link would open the file.
    pub fn refuse_second_links(&self) -> io::Result<()> {
        let sides = self.side_files()?;
        for path in self.named().chain(&sides) {
            let links = match std::fs::metadata(path) {
                Ok(m) => m.nlink(),
                // A side file that went away meanwhile.
                Err(e) if e.kind() == io::ErrorKind::NotFound && sides.contains(path) => continue,
                Err(e) => return Err(io::Error::other(format!("{}: {e}", path.display()))),
            };
            if links > 1 {
                return Err(io::Error::other(
                    SECOND_LINK
                        .replace("{path}", &path.display().to_string())
                        .replace("{n}", &links.to_string()),
                ));
            }
        }
        Ok(())
    }

    /// The profile, with no network. It names the paths by parameter only.
    pub fn profile(&self) -> String {
        self.profile_with(NETWORK)
    }

    /// The same profile, but the child reaches TCP `port` of `localhost` (kureha#221).
    pub fn bounded_profile(&self, port: u16) -> String {
        self.profile_with(&network_to(port))
    }

    fn profile_with(&self, network: &str) -> String {
        let mut out = format!("{BASE}{network}(deny file-read* file-write*");
        for i in 0..self.dbs.len() {
            out.push_str(&format!(
                "\n  (prefix (param \"DB{i}\")) (prefix (param \"DB{i}_DATA\"))"
            ));
        }
        for i in 0..self.files.len() {
            out.push_str(&format!(
                "\n  (literal (param \"FILE{i}\")) (literal (param \"FILE{i}_DATA\"))"
            ));
        }
        out.push_str(")\n");
        out
    }

    /// The profile's parameters for a child whose own folder is `own` (resolved).
    pub fn params(&self, own: &Path) -> io::Result<Vec<(String, String)>> {
        let mut out = vec![("OWN".to_string(), text(own)?.to_string())];
        for (kind, paths) in [("DB", &self.dbs), ("FILE", &self.files)] {
            for (i, p) in paths.iter().enumerate() {
                let p = text(p)?;
                out.push((format!("{kind}{i}"), p.to_string()));
                out.push((format!("{kind}{i}_DATA"), other_place(p)));
            }
        }
        Ok(out)
    }

    /// The command line that runs `argv` under the profile, `own` being its folder.
    pub fn command(&self, own: &Path, argv: &[String]) -> io::Result<Vec<String>> {
        Ok(line_of(self.profile(), self.params(own)?, argv))
    }

    /// The same with the profile bounded to `port` (kureha#221).
    pub fn bounded_command(
        &self,
        own: &Path,
        port: u16,
        argv: &[String],
    ) -> io::Result<Vec<String>> {
        Ok(line_of(self.bounded_profile(port), self.params(own)?, argv))
    }
}

/// The same file's path on the data volume, or without it when `path` already names it.
pub fn other_place(path: &str) -> String {
    match path.strip_prefix(DATA_VOLUME) {
        Some(rest) if rest.starts_with('/') => rest.to_string(),
        _ => format!("{DATA_VOLUME}{path}"),
    }
}

fn text(path: &Path) -> io::Result<&str> {
    path.to_str()
        .filter(|p| !p.chars().any(char::is_control))
        .ok_or_else(|| {
            io::Error::other(PATH_NOT_TAKEN.replace("{path}", &format!("{:?}", path.display())))
        })
}
