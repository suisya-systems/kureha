//! The text of the macOS sandbox profile a model child runs under (kureha#111), the paths it
//! protects, and the command line that starts a program under it. `isolate_macos.rs` runs it.
//! This module is built on every system, so that a Linux CI tests the text.
//!
//! The profile denies by default. It allows reading, except the protected files (the DB and the
//! files named after it, the token, makiba's keys by name, kureha#272, and the outside program's
//! folders with all beneath them, kureha#317); writing the child's own folder and `/dev/null`; and no network, but for the one rule of the network's bound
//! (kureha#221) in its marked place, when the child has one: TCP over IPv4 to one port of
//! `localhost`, the relay's door (`netns_macos.rs`).
//!
//! Measured on macOS 26.7.5 (Intel, 2026-12-22): a rule's operation counts before its filter.
//! `(deny file* ...)` beside `(allow file-read*)` refuses no read, while
//! `(deny file-read* file-write* ...)` does. So the deny of the protected files names exactly
//! the file operations that are allowed elsewhere, and it stands last. launchd starts a job for
//! a sandboxed program only where the profile grants `job-creation`: this one does not.

use super::path_walk::is_file;
use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

/// The program that applies a profile and then becomes the program it is given.
pub const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";

/// Where macOS shows the files of `/Users`, `/private` and the like a second time.
pub(super) const DATA_VOLUME: &str = "/System/Volumes/Data";

/// The characters of a path no pattern can hold as themselves (`any_case`).
pub(super) const ANY_CHARACTER: [char; 5] = ['"', '\\', '[', ']', '^'];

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
    /// makiba's keys (kureha#272), there or not: every file whose path begins with one.
    keys: Vec<PathBuf>,
    /// The outside program's folders (kureha#317), there or not: each and all beneath it, but not
    /// a neighbour whose name begins the same.
    folders: Vec<PathBuf>,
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
        Ok(Protected {
            dbs,
            files,
            keys: Vec::new(),
            folders: Vec::new(),
        })
    }

    /// The same, with makiba's keys (`src/makiba/keys.rs`), by paths with no link in them. They need
    /// not exist.
    pub fn with_keys<'a>(
        mut self,
        keys: impl IntoIterator<Item = &'a PathBuf>,
    ) -> io::Result<Protected> {
        for key in keys {
            text(key)?;
            self.keys.push(key.clone());
        }
        Ok(self)
    }

    /// The same, with the outside program's folders (`desk_folder.rs`), by paths with no link in
    /// them. They need not exist.
    pub fn with_folders<'a>(
        mut self,
        folders: impl IntoIterator<Item = &'a PathBuf>,
    ) -> io::Result<Protected> {
        for folder in folders {
            text(folder)?;
            self.folders.push(folder.clone());
        }
        Ok(self)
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
        // A key need not be there, and its name may be a link: only a file counts.
        let mut keys: Vec<&PathBuf> = Vec::new();
        for key in &self.keys {
            if is_file(key)? {
                keys.push(key);
            }
        }
        for path in self.named().chain(&sides).chain(keys.iter().copied()) {
            let may_go = sides.contains(path) || keys.contains(&path);
            let links = match std::fs::metadata(path) {
                Ok(m) => m.nlink(),
                // A side file or a key that went away meanwhile.
                Err(e) if e.kind() == io::ErrorKind::NotFound && may_go => continue,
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

    /// The profile, with no network. It names the paths by parameter only, but for the patterns of
    /// the keys and the folders: a pattern takes no parameter.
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
        for (i, key) in self.keys.iter().enumerate() {
            // Taken by `with_keys`, so it is text.
            let key = key.to_string_lossy();
            for (name, path) in [
                (format!("KEY{i}"), key.to_string()),
                (format!("KEY{i}_DATA"), other_place(&key)),
            ] {
                out.push_str(&format!(
                    "\n  (prefix (param \"{name}\")) (regex #\"{}\")",
                    any_case(&path)
                ));
            }
        }
        for (i, folder) in self.folders.iter().enumerate() {
            // Taken by `with_folders`, so it is text.
            let folder = folder.to_string_lossy();
            for (name, path) in [
                (format!("FOLDER{i}"), folder.to_string()),
                (format!("FOLDER{i}_DATA"), other_place(&folder)),
            ] {
                // The pattern holds the folder made, or made again, in another letter case.
                out.push_str(&format!(
                    "\n  (subpath (param \"{name}\")) (regex #\"{}(/|$)\")",
                    any_case(&path)
                ));
            }
        }
        out.push_str(")\n");
        out
    }

    /// The profile's parameters for a child whose own folder is `own` (resolved).
    pub fn params(&self, own: &Path) -> io::Result<Vec<(String, String)>> {
        let mut out = vec![("OWN".to_string(), text(own)?.to_string())];
        for (kind, paths) in [
            ("DB", &self.dbs),
            ("FILE", &self.files),
            ("KEY", &self.keys),
            ("FOLDER", &self.folders),
        ] {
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

/// A pattern for every path that begins with `path` in any letter case. A file made later opens by
/// `path` whatever case its maker used where the volume ignores case, and the sandbox matches the
/// name it was made with. Nothing of a path can end the pattern or change its meaning: a mark
/// stands for itself in a class of its own, and the five that could not (`"`, `\`, `[`, `]`, `^`)
/// are matched by any character.
///
/// A part of the path that holds a character outside ASCII is matched by any whole part: such a name
/// opens under other cases and forms that no pattern lists. Refusing too much is chosen over too
/// little; `src/makiba/keys.rs` says what follows from it.
fn any_case(path: &str) -> String {
    let parts = path.split('/').map(|part| {
        if !part.is_ascii() {
            return "[^/]+".to_string();
        }
        let mut out = String::new();
        for c in part.chars() {
            match c {
                c if c.is_ascii_alphabetic() => {
                    out.extend(['[', c.to_ascii_uppercase(), c.to_ascii_lowercase(), ']']);
                }
                '0'..='9' | '-' | '_' => out.push(c),
                c if ANY_CHARACTER.contains(&c) => out.push('.'),
                c => out.extend(['[', c, ']']),
            }
        }
        out
    });
    format!("^{}", parts.collect::<Vec<_>>().join("/"))
}

fn text(path: &Path) -> io::Result<&str> {
    path.to_str()
        .filter(|p| !p.chars().any(char::is_control))
        .ok_or_else(|| {
            io::Error::other(PATH_NOT_TAKEN.replace("{path}", &format!("{:?}", path.display())))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pattern_takes_any_letter_case_and_nothing_of_a_path_as_its_own() {
        assert_eq!(any_case("/Ab-1_c.key"), "^/[Aa][Bb]-1_[Cc][.][Kk][Ee][Yy]");
        assert_eq!(any_case("/a\"b\\(1)[2]^*"), "^/[Aa].[Bb].[(]1[)].2..[*]");
        // A part with a character outside ASCII is any part, and only that one.
        assert_eq!(any_case("/U/山 a/k.b"), "^/[Uu]/[^/]+/[Kk][.][Bb]");
        assert_eq!(any_case("/a/x\"鍵"), "^/[Aa]/[^/]+");
    }

    #[test]
    fn folders_are_denied_whole_in_the_last_rule_and_change_nothing_else() {
        let plain = Protected {
            dbs: vec!["/s/db".into()],
            files: vec!["/t/token".into()],
            keys: vec!["/k/person.key".into()],
            folders: Vec::new(),
        };
        let with = plain.clone().with_folders([&"/W/desk".into()]).unwrap();
        let added = "\n  (subpath (param \"FOLDER0\")) (regex #\"^/[Ww]/[Dd][Ee][Ss][Kk](/|$)\")\
             \n  (subpath (param \"FOLDER0_DATA\")) (regex #\"^/[Ss][Yy][Ss][Tt][Ee][Mm]/\
             [Vv][Oo][Ll][Uu][Mm][Ee][Ss]/[Dd][Aa][Tt][Aa]/[Ww]/[Dd][Ee][Ss][Kk](/|$)\")";
        for (without, with) in [
            (plain.profile(), with.profile()),
            (plain.bounded_profile(4000), with.bounded_profile(4000)),
        ] {
            let rule = without.strip_suffix(")\n").unwrap();
            assert_eq!(with, format!("{rule}{added})\n"));
        }
        let own = Path::new("/own");
        let mut params = plain.params(own).unwrap();
        params.push(("FOLDER0".into(), "/W/desk".into()));
        params.push(("FOLDER0_DATA".into(), "/System/Volumes/Data/W/desk".into()));
        assert_eq!(with.params(own).unwrap(), params);
        assert!(plain.with_folders([&"/a\nb".into()]).is_err());
    }

    #[test]
    fn keys_are_denied_by_name_in_the_last_rule_and_change_nothing_else() {
        let dir = std::env::temp_dir().join(format!("kureha-seatbelt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let dir = dir.canonicalize().unwrap();
        std::fs::write(dir.join("db"), "db").unwrap();
        let plain = Protected::resolve(&dir.join("db"), &[]).unwrap();
        let (there, later) = (dir.join("person.key"), dir.join("no/such/operator.key"));
        std::fs::write(&there, "key").unwrap();
        let keyed = plain.clone().with_keys([&there, &later]).unwrap();

        let added = [&there, &later].into_iter().enumerate().map(|(i, p)| {
            let p = p.to_str().unwrap();
            let (here, twin) = (any_case(p), any_case(&other_place(p)));
            format!(
                "\n  (prefix (param \"KEY{i}\")) (regex #\"{here}\")\
                 \n  (prefix (param \"KEY{i}_DATA\")) (regex #\"{twin}\")"
            )
        });
        let added: String = added.collect();
        for (without, with) in [
            (plain.profile(), keyed.profile()),
            (plain.bounded_profile(4000), keyed.bounded_profile(4000)),
        ] {
            let rule = without.strip_suffix(")\n").unwrap();
            assert_eq!(with, format!("{rule}{added})\n"));
        }
        let mut params = plain.params(&dir).unwrap();
        for (i, p) in [&there, &later].into_iter().enumerate() {
            let p = p.to_str().unwrap();
            params.push((format!("KEY{i}"), p.to_string()));
            params.push((format!("KEY{i}_DATA"), other_place(p)));
        }
        assert_eq!(keyed.params(&dir).unwrap(), params);
        assert!(plain.clone().with_keys([&dir.join("a\nb")]).is_err());

        // A key that is not there has no second link; one that is there must not have one.
        keyed.refuse_second_links().unwrap();
        std::fs::hard_link(&there, dir.join("second")).unwrap();
        let said = keyed.refuse_second_links().unwrap_err().to_string();
        assert!(said.starts_with(there.to_str().unwrap()), "{said}");
        plain.refuse_second_links().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
