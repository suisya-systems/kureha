//! Following a path to where it leads, through links and to what does not exist yet, so that a rule
//! can name the place before anything is made there; and building rules again while the way changes.
//! It knows nothing of whose paths they are.

use std::collections::{BTreeSet, VecDeque};
use std::ffi::{OsStr, OsString};
use std::fs::Metadata;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};

/// The most symbolic links followed on the way to one key.
const MAX_LINKS: usize = 40;

/// The most times the rules are built while the keys' folders change under them.
pub(crate) const MAX_BUILDS: usize = 5;

/// Builds the rules for the names `resolve` gives, and again while the names differ after the
/// building: a folder made meanwhile may be listed under another letter case than the one looked
/// for, and would be granted.
pub(crate) fn settled<N: PartialEq, T>(
    mut resolve: impl FnMut() -> io::Result<N>,
    mut build: impl FnMut(&N) -> io::Result<T>,
) -> io::Result<(N, T)> {
    let mut names = resolve()?;
    for _ in 0..MAX_BUILDS {
        let built = build(&names)?;
        let now = resolve()?;
        if now == names {
            return Ok((names, built));
        }
        names = now;
    }
    Err(io::Error::from(io::ErrorKind::ResourceBusy))
}

/// Where a key's path leads, or that of the folders of `desk_folder.rs`.
pub(crate) struct End {
    pub(crate) path: PathBuf,
    /// That path, with the key's name in each folder where it was a link. A folder at the key's
    /// name is refused with all that is in it: a key may take its place. Only `/` gives none.
    pub(crate) names: BTreeSet<PathBuf>,
    pub(crate) held: bool,
}

pub(crate) fn shown(path: &Path, e: io::Error) -> io::Error {
    io::Error::other(format!("{}: {e}", path.display()))
}

pub(crate) fn absent(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
    )
}

pub(crate) fn closed(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::PermissionDenied
}

/// Whether a regular file stands at `path` itself. One that is not there, or in a folder this user
/// may not enter, is none; any other error is given.
pub(crate) fn is_file(path: &Path) -> io::Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(m) => Ok(m.is_file()),
        Err(e) if absent(&e) || closed(&e) => Ok(false),
        Err(e) => Err(shown(path, e)),
    }
}

/// The parts of `path` below its start. `..` is kept: it is taken at its turn, after the links.
fn parts(path: &Path) -> Vec<OsString> {
    path.components()
        .filter(|c| matches!(c, Component::Normal(_) | Component::ParentDir))
        .map(|c| c.as_os_str().to_os_string())
        .collect()
}

/// Follows `path` one part at a time, through links to what does not exist yet too. A relative
/// path starts at the working folder.
pub(crate) fn walk(path: &Path) -> io::Result<End> {
    let mut at = if path.is_absolute() {
        PathBuf::from("/")
    } else {
        std::env::current_dir()?
    };
    let mut left = VecDeque::from(parts(path));
    let mut names = BTreeSet::new();
    let (mut links, mut entered) = (0, true);
    while let Some(part) = left.pop_front() {
        if part == ".." {
            at.pop();
            continue;
        }
        let mut next = at.join(&part);
        let found = std::fs::symlink_metadata(&next);
        if let Ok(m) = &found {
            next = at.join(as_listed(&at, &part, m));
        }
        match found {
            Ok(m) if m.is_symlink() => {
                links += 1;
                if links > MAX_LINKS {
                    return Err(shown(path, io::Error::from_raw_os_error(libc::ELOOP)));
                }
                let target = std::fs::read_link(&next).map_err(|e| shown(&next, e))?;
                if left.is_empty() {
                    names.insert(in_true_folder(&next));
                }
                if target.is_absolute() {
                    at = PathBuf::from("/");
                }
                for part in parts(&target).into_iter().rev() {
                    left.push_front(part);
                }
                continue;
            }
            Ok(_) => {}
            Err(e) if absent(&e) => {}
            Err(e) if closed(&e) => entered = false,
            Err(e) => return Err(shown(&next, e)),
        }
        at = next;
    }
    let folder = at.parent().is_some_and(Path::is_dir);
    let at = in_true_folder(&at);
    let held = match std::fs::symlink_metadata(&at) {
        // The path names no file: a rule for `/` would refuse everything.
        Ok(_) if at.file_name().is_none() => {
            return Ok(End {
                path: at,
                names,
                held: false,
            });
        }
        Ok(m) if m.is_file() => {
            // The name as the folder has it, where letter case is ignored.
            names.insert(at.canonicalize().unwrap_or_else(|_| at.clone()));
            true
        }
        Ok(_) => false,
        Err(e) if absent(&e) => folder,
        Err(e) if closed(&e) => false,
        Err(e) => return Err(shown(&at, e)),
    };
    names.insert(at.clone());
    Ok(End {
        path: at,
        names,
        held: held && entered,
    })
}

/// The name the folder `dir` lists for what opens there as `name` (`m` is its metadata). A folder
/// may ignore letter case, on Linux too, and the rules go by the listed names. `name` itself when
/// it is listed, or when the folder cannot be listed.
pub(crate) fn as_listed(dir: &Path, name: &OsStr, m: &Metadata) -> OsString {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return name.to_os_string();
    };
    let listed: Vec<OsString> = entries.flatten().map(|e| e.file_name()).collect();
    if listed.iter().any(|n| n == name) {
        return name.to_os_string();
    }
    let lower = |n: &OsStr| n.to_string_lossy().to_lowercase();
    let same = |n: &&OsString| {
        std::fs::symlink_metadata(dir.join(n))
            .is_ok_and(|other| (other.dev(), other.ino()) == (m.dev(), m.ino()))
    };
    let mut same: Vec<&OsString> = listed.iter().filter(same).collect();
    // Of several hard links, the one that differs in letter case.
    same.sort_by_key(|n| lower(n) != lower(name));
    same.first().map_or(name.to_os_string(), |n| (*n).clone())
}

/// `path` with the folders above it that exist spelled as the system spells them (macOS ignores
/// letter case in a name, and its sandbox does not).
fn in_true_folder(path: &Path) -> PathBuf {
    for folder in path.ancestors().skip(1) {
        if let (Ok(real), Ok(rest)) = (folder.canonicalize(), path.strip_prefix(folder)) {
            return real.join(rest);
        }
    }
    path.to_path_buf()
}
