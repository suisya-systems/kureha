//! Where makiba keeps its key files, and the names the model children are refused (kureha#272).
//! Built on every system; `isolate.rs` and `isolate_macos.rs` hold the names with their own means.
//!
//! The files are found by makiba's own rule, as its `src/cli.rs` has it at commit ccb3b96d:
//!
//! - `person.key`: `$MAKIBA_PERSON_KEY`, else `${XDG_CONFIG_HOME:-$HOME/.config}/makiba/person.key`;
//! - `operator.key`, `approval.key`, `gate.key`: `$MAKIBA_OPERATOR_KEY`, `$MAKIBA_APPROVAL_KEY`,
//!   `$MAKIBA_GATE_KEY`, else beside the person key;
//! - `reader.token`: beside the person key.
//!
//! A key is protected by its folder and its name, so that it need not exist: a key made after the
//! start, also in a folder made after it, is refused as well, and so is every name that begins with
//! a key's name. kureha opens a key file only for the proof at the start, and reads nothing of it.
//!
//! What this does not cover:
//! - a makiba that finds its keys by other variables than this process has, or by a relative path
//!   from another working folder: kureha then protects another place;
//! - a link made or changed after the start, or put in the place of a folder (or a folder in its
//!   place), at a key's name or on the way to it: where it leads is known at the next start;
//! - a link behind a folder this user may not enter at the start, when the folder is opened to this
//!   user later: the start could not see it. The person key is then not held;
//! - on a macOS volume that ignores letter case, a key made later under a name with a character
//!   outside ASCII that opens by the all-ASCII name looked for. Its maker must have written that
//!   character; makiba does not. 13 single characters measured on this volume (APFS, macOS 26);
//!   combinations not tried: the Kelvin sign (U+212A, `k`); the long s (U+017F, `s`); the ligatures
//!   U+FB00 to U+FB06 (`ff`, `fl`, `st` and the like) and the others, U+00DF and U+1E9E (`ss`),
//!   U+037E (`;`), U+1FEF (`` ` ``). That the child can read such a file is inferred, not seen;
//! - on Linux, a file or folder that was there at the start and is moved to a key's name, or to the
//!   place of a key's folder, later: it keeps the reading it was granted at the start, and a folder
//!   so moved gives it to the keys made in it too. The child itself can move nothing there;
//! - a copy of a key elsewhere, and what a process of makiba holds in memory.
//!
//! What this refuses beyond the keys, on macOS: a part of a key's path (between two slashes) that
//! holds a character outside ASCII is refused as any name in its place, as such a name opens under
//! other letter cases and forms (`any_case` in `seatbelt.rs`). So `/Users/<such a name>/keys/k` is
//! refused in every folder of `/Users`, and a key whose own name is such has its whole folder refused
//! to the child. If that folder holds what the child must read too, the start or the child fails,
//! visibly: give the key an ASCII name, or a folder of its own.

use std::collections::{BTreeSet, VecDeque};
use std::ffi::{OsStr, OsString};
use std::fs::Metadata;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};

/// The keys with a variable of their own, beside the person key when it is not set.
const BESIDE: [(&str, &str); 3] = [
    ("MAKIBA_OPERATOR_KEY", "operator.key"),
    ("MAKIBA_APPROVAL_KEY", "approval.key"),
    ("MAKIBA_GATE_KEY", "gate.key"),
];
const READER_TOKEN: &str = "reader.token";

/// The most symbolic links followed on the way to one key.
const MAX_LINKS: usize = 40;

/// Where the key files are looked for, as the variables name them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MakibaKeys {
    person: Option<PathBuf>,
    others: Vec<PathBuf>,
}

impl MakibaKeys {
    /// From this process's environment.
    pub fn from_env() -> MakibaKeys {
        MakibaKeys::found(|name| std::env::var_os(name))
    }

    /// From `var`, which gives a variable's value. One set to nothing counts as not set.
    pub fn found(var: impl Fn(&str) -> Option<OsString>) -> MakibaKeys {
        let var = |name: &str| var(name).filter(|v| !v.is_empty()).map(PathBuf::from);
        let person = var("MAKIBA_PERSON_KEY").or_else(|| {
            var("XDG_CONFIG_HOME")
                .or_else(|| var("HOME").map(|home| home.join(".config")))
                .map(|config| config.join("makiba/person.key"))
        });
        let beside = |name: &str| person.as_ref().map(|p| p.with_file_name(name));
        let mut others: Vec<PathBuf> = BESIDE
            .iter()
            .filter_map(|(own, name)| var(own).or_else(|| beside(name)))
            .collect();
        others.extend(beside(READER_TOKEN));
        MakibaKeys { person, others }
    }

    /// Follows each path to the names to protect.
    pub(super) fn resolve(&self) -> io::Result<KeyNames> {
        let mut out = KeyNames::default();
        if let Some(path) = &self.person {
            let end = walk(path)?;
            out.person = end.held.then(|| end.path.clone());
            out.names.extend(end.names);
        }
        for path in &self.others {
            out.names.extend(walk(path)?.names);
        }
        Ok(out)
    }
}

/// The most times the rules are built while the keys' folders change under them.
pub(super) const MAX_BUILDS: usize = 5;

/// Builds the rules for the names `resolve` gives, and again while the names differ after the
/// building: a folder made meanwhile may be listed under another letter case than the one looked
/// for, and would be granted.
pub(super) fn settled<N: PartialEq, T>(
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

/// The names to protect, by paths with no link in them.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct KeyNames {
    /// Every file whose path begins with one is protected.
    pub(super) names: BTreeSet<PathBuf>,
    /// The person key, when its folder was there and nothing but a file stood at its name.
    pub(super) person: Option<PathBuf>,
}

impl KeyNames {
    /// The key files there are now, each opened here once and closed unread, so that a refusal
    /// the throwaway child meets is the isolation's. One this user may not open is left out: the
    /// child is the same user.
    pub(super) fn openable(&self) -> io::Result<Vec<PathBuf>> {
        let mut out = Vec::new();
        for path in &self.names {
            if !is_file(path)? {
                continue;
            }
            match std::fs::File::open(path) {
                Ok(_) => out.push(path.clone()),
                Err(e) if absent(&e) || closed(&e) => {}
                Err(e) => return Err(shown(path, e)),
            }
        }
        Ok(out)
    }
}

/// Where a key's path leads, or that of the folders of `desk_folder.rs`.
pub(super) struct End {
    pub(super) path: PathBuf,
    /// That path, with the key's name in each folder where it was a link. A folder at the key's
    /// name is refused with all that is in it: a key may take its place. Only `/` gives none.
    pub(super) names: BTreeSet<PathBuf>,
    held: bool,
}

fn shown(path: &Path, e: io::Error) -> io::Error {
    io::Error::other(format!("{}: {e}", path.display()))
}

pub(super) fn absent(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
    )
}

fn closed(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::PermissionDenied
}

/// Whether a regular file stands at `path` itself. One that is not there, or in a folder this user
/// may not enter, is none; any other error is given.
pub(super) fn is_file(path: &Path) -> io::Result<bool> {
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
pub(super) fn walk(path: &Path) -> io::Result<End> {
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
fn as_listed(dir: &Path, name: &OsStr, m: &Metadata) -> OsString {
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::sync::atomic::{AtomicU64, Ordering};

    /// A fresh folder by its real path, removed on drop.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Scratch {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let d = std::env::temp_dir().join(format!(
                "kureha-keys-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = std::fs::remove_dir_all(&d);
            std::fs::create_dir_all(&d).unwrap();
            Scratch(d.canonicalize().unwrap())
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn found(vars: &[(&str, &str)]) -> (Option<String>, Vec<String>) {
        let keys = MakibaKeys::found(|name| {
            let at = vars.iter().find(|(k, _)| *k == name)?;
            Some(OsString::from(at.1))
        });
        let s = |p: &PathBuf| p.to_str().unwrap().to_string();
        (
            keys.person.as_ref().map(s),
            keys.others.iter().map(s).collect(),
        )
    }

    // makiba's rule (its src/cli.rs at ccb3b96d), for each setting of the variables.
    #[test]
    fn the_keys_are_found_as_makiba_finds_them() {
        let beside = |dir: &str| {
            ["operator.key", "approval.key", "gate.key", "reader.token"]
                .map(|n| format!("{dir}/{n}"))
                .to_vec()
        };
        let home = ("HOME", "/h");
        let table = [
            (vec![home], "/h/.config/makiba"),
            (vec![home, ("XDG_CONFIG_HOME", "/x")], "/x/makiba"),
            (vec![home, ("XDG_CONFIG_HOME", "")], "/h/.config/makiba"),
            (vec![home, ("MAKIBA_PERSON_KEY", "")], "/h/.config/makiba"),
        ];
        for (vars, dir) in table {
            assert_eq!(
                found(&vars),
                (Some(format!("{dir}/person.key")), beside(dir)),
                "{vars:?}"
            );
        }
        let person = ("MAKIBA_PERSON_KEY", "/k/mine");
        assert_eq!(
            found(&[home, ("XDG_CONFIG_HOME", "/x"), person]),
            (Some("/k/mine".into()), beside("/k"))
        );
        let own = [
            ("MAKIBA_OPERATOR_KEY", "/o/1"),
            ("MAKIBA_APPROVAL_KEY", "/a/2"),
            ("MAKIBA_GATE_KEY", "g/3"),
        ];
        let named = |token: &str| -> Vec<String> {
            ["/o/1", "/a/2", "g/3", token].map(String::from).into()
        };
        assert_eq!(
            found(&[home, person, own[0], own[1], own[2]]),
            (Some("/k/mine".into()), named("/k/reader.token"))
        );
        assert_eq!(
            found(&own),
            (None, ["/o/1", "/a/2", "g/3"].map(String::from).into())
        );
        assert_eq!(found(&[]), (None, vec![]));
    }

    /// Where `path` leads as the person key: its names, and whether it is held.
    fn person(path: &Path) -> (Vec<PathBuf>, bool) {
        let keys = MakibaKeys {
            person: Some(path.to_path_buf()),
            others: Vec::new(),
        };
        let names = keys.resolve().unwrap();
        if let Some(p) = &names.person {
            assert!(names.names.contains(p), "{names:?}");
        }
        let held = names.person.is_some();
        (names.names.into_iter().collect(), held)
    }

    #[test]
    fn a_key_is_held_by_name_when_its_folder_is_there() {
        let dir = Scratch::new();
        let d = &dir.0;
        std::fs::write(d.join("key"), "k").unwrap();
        std::fs::create_dir(d.join("folder")).unwrap();
        assert_eq!(person(&d.join("key")), (vec![d.join("key")], true));
        assert_eq!(person(&d.join("later")), (vec![d.join("later")], true));
        // No folder: the name is refused all the same, and the key is not held.
        let far = d.join("no/such/key");
        assert_eq!(person(&far), (vec![far.clone()], false));
        // A file where the folder should be, and a folder where the key should be.
        let under = d.join("key/person.key");
        assert_eq!(person(&under), (vec![under.clone()], false));
        assert_eq!(person(&d.join("folder")), (vec![d.join("folder")], false));
        assert_eq!(person(Path::new("/")), (vec![], false));
        assert_eq!(
            MakibaKeys::default().resolve().unwrap(),
            KeyNames::default()
        );
    }

    // A folder that ignores letter case opens `makiba` where it lists `Makiba`. No test can make
    // one on Linux, so the name that is not listed is given with the metadata it would open.
    #[test]
    fn a_name_is_taken_as_its_folder_lists_it() {
        let dir = Scratch::new();
        let d = &dir.0;
        for name in ["Makiba", "other"] {
            std::fs::create_dir(d.join(name)).unwrap();
        }
        let m = std::fs::symlink_metadata(d.join("Makiba")).unwrap();
        for name in ["makiba", "Makiba"] {
            assert_eq!(as_listed(d, name.as_ref(), &m), "Makiba");
        }
        assert_eq!(as_listed(&d.join("none"), "makiba".as_ref(), &m), "makiba");
        // Two hard links: the one that differs in letter case only.
        std::fs::write(d.join("a"), "k").unwrap();
        std::fs::hard_link(d.join("a"), d.join("Key")).unwrap();
        let m = std::fs::symlink_metadata(d.join("a")).unwrap();
        assert_eq!(as_listed(d, "key".as_ref(), &m), "Key");
        // The whole walk, where this volume ignores letter case.
        if d.join("makiba").exists() {
            let (names, _) = person(&d.join("makiba/person.key"));
            assert_eq!(names, [d.join("Makiba/person.key")]);
        }
    }

    #[test]
    fn links_are_followed_also_to_what_is_not_there() {
        let dir = Scratch::new();
        let d = &dir.0;
        std::fs::create_dir(d.join("real")).unwrap();
        // A folder's link to a missing folder, relative.
        symlink("real/makiba", d.join("makiba")).unwrap();
        let end = d.join("real/makiba/person.key");
        assert_eq!(person(&d.join("makiba/person.key")), (vec![end], false));
        // The key's own link, to a file that is not there: both names.
        symlink(d.join("real/other"), d.join("key")).unwrap();
        assert_eq!(
            person(&d.join("key")),
            (vec![d.join("key"), d.join("real/other")], true)
        );
        // `..` back from a missing part still meets the link after it.
        symlink("real", d.join("link")).unwrap();
        assert_eq!(
            person(&d.join("gone/../link/person.key")),
            (vec![d.join("real/person.key")], true)
        );
        // A link to a folder at the key's name: both names, and no key is held.
        assert_eq!(
            person(&d.join("link")),
            (vec![d.join("link"), d.join("real")], false)
        );
        // Links in a circle.
        symlink("b", d.join("a")).unwrap();
        symlink("a", d.join("b")).unwrap();
        assert!(walk(&d.join("a")).is_err());
    }

    // A link stands for a folder that ignores letter case: both change where the key's path leads.
    #[test]
    fn rules_are_built_again_when_the_way_to_a_key_changes_meanwhile() {
        let dir = Scratch::new();
        let d = &dir.0;
        std::fs::create_dir(d.join("real")).unwrap();
        let keys = MakibaKeys {
            person: Some(d.join("makiba/person.key")),
            others: Vec::new(),
        };
        let mut built = Vec::new();
        let (names, last) = settled(
            || keys.resolve(),
            |names| {
                if built.is_empty() {
                    symlink("real", d.join("makiba"))?;
                }
                built.push(names.names.clone());
                Ok(built.len())
            },
        )
        .unwrap();
        assert_eq!(last, 2);
        assert_eq!(built[0], [d.join("makiba/person.key")].into());
        assert_eq!(built[1], [d.join("real/person.key")].into());
        assert_eq!(names.person, Some(d.join("real/person.key")));

        // One that never settles is refused.
        let mut n = 0;
        let changing = || {
            n += 1;
            Ok(KeyNames {
                names: [PathBuf::from(format!("/k{n}"))].into(),
                person: None,
            })
        };
        assert!(settled(changing, |_| Ok(())).is_err());
    }

    // An error that says neither "not there" nor "not yours" is given, not taken for no key.
    #[test]
    fn a_key_that_cannot_be_looked_at_is_an_error() {
        let long = Path::new("/").join("k".repeat(5000));
        assert!(is_file(&long).is_err());
        let names = KeyNames {
            names: [long].into(),
            person: None,
        };
        assert!(names.openable().is_err());
    }

    #[test]
    fn a_relative_path_starts_at_the_working_folder() {
        let here = std::env::current_dir().unwrap().canonicalize().unwrap();
        let (names, held) = person(Path::new("no-such-makiba-key"));
        assert_eq!((names, held), (vec![here.join("no-such-makiba-key")], true));
    }

    // #9 asks the bot: until the start said so, the person key is not protected.
    #[tokio::test]
    async fn the_bot_says_which_person_key_is_protected() {
        use crate::bot::{Bot, ChildModel, Config, StderrLog, config, discord::SerenityDiscord};
        use std::{sync::Arc, time::Duration};
        let dir = Scratch::new();
        let token = dir.0.join("token");
        std::fs::write(&token, "made-up").unwrap();
        std::fs::set_permissions(&token, std::fs::Permissions::from_mode(0o600)).unwrap();
        let config = Config {
            person: 1,
            defer_after: Duration::from_secs(1),
            stop_limit: Duration::from_secs(1),
        };
        let discord = SerenityDiscord::new(&config::read_token(&token).unwrap());
        let model = ChildModel::new(vec!["true".into()]);
        let bot = Bot::new(config, Arc::new(discord), model, Arc::new(StderrLog));
        assert_eq!(bot.protected_person_key(), None);
        bot.set_protected_person_key(Some("/k/person.key".into()));
        assert_eq!(
            bot.clone().protected_person_key(),
            Some("/k/person.key".into())
        );
    }

    #[test]
    fn only_a_key_file_this_user_can_open_is_tried() {
        let dir = Scratch::new();
        let d = &dir.0;
        for name in ["open", "shut"] {
            std::fs::write(d.join(name), "k").unwrap();
        }
        std::fs::set_permissions(d.join("shut"), std::fs::Permissions::from_mode(0o000)).unwrap();
        symlink("open", d.join("link")).unwrap();
        let keys = MakibaKeys {
            person: Some(d.join("shut")),
            others: vec![d.join("link"), d.join("later")],
        };
        let names = keys.resolve().unwrap();
        assert_eq!(names.person, Some(d.join("shut")));
        assert_eq!(names.names.len(), 4);
        // Root opens any file.
        // SAFETY: a plain system call.
        if unsafe { libc::geteuid() } != 0 {
            assert_eq!(names.openable().unwrap(), [d.join("open")]);
        }
    }
}
