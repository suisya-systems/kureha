//! The folder of the outside program that looks into questions ("the desk" of
//! `docs/outside-job.md`), which the model children are refused with all that is in it or made in
//! it later (kureha#317). `KUREHA_DESK_DIR` names it. Built on every system; `isolate.rs` and
//! `isolate_macos.rs` hold the folders with their own means, and the proof at the start tries each.
//!
//! Every path ever given stays refused, also with the setting gone: at each start, before the rules
//! are built, the path as given and the folder it leads to with every link followed are written into
//! the table `desk_folder`, whose rows nothing changes or removes. So are the places where the paths
//! of the table lead by then. A folder that could never be let go of again without harm is refused
//! instead, and not written: one that holds what the model needs or what kureha is made of, and one
//! whose own name the macOS rule could only take as any name (`any_case` in `seatbelt.rs`).
//!
//! What this does not cover:
//! - a copy of a file elsewhere; a hard link to one made while kureha runs (one that is there at the
//!   start stops it); a link inside the folder to a file outside it: that file is not in the folder;
//! - the time before kureha was first given the folder. That includes a second kureha that already
//!   runs on the same record when this one is given it;
//! - a start that stops before it comes to the folders (another setting is wrong, the record does
//!   not open, the mount table cannot be read) or hangs on an earlier path. It writes no folder, and
//!   no model child runs in it. When the setting is taken away, or a link turned again, before the
//!   next start that comes so far, a model child can read all of the folder nobody wrote down;
//! - a model command given by its bare name that is not on `PATH` at the start: its folder is not
//!   known, may be written down as the outside program's, and stops each start once it is back;
//! - a folder refused as too wide or by its name: it is not written, so with the setting taken away
//!   kureha does not know it;
//! - another record (another `KUREHA_DB`, or an old copy put back), which does not know the folders
//!   written since;
//! - a link on the way to the folder turned while kureha runs: known at the next start;
//! - on Linux, a file or folder that was there at the start directly in a folder above a protected
//!   one, and is moved into this folder later: it keeps the reading it was granted (the gap accepted
//!   for the keys, kureha#272);
//! - on macOS, the folder made while kureha runs under a name with one of the few characters outside
//!   ASCII that open by an ASCII name (listed in `makiba_keys.rs`).

use super::config::{self, Desk};
use super::makiba_keys::{End, MAX_BUILDS, absent, walk};
use super::seatbelt::{ANY_CHARACTER, DATA_VOLUME};
use super::workroot::WORK_ROOT_PREFIX;
use crate::{Error, store};

use jiff::Timestamp;
use rusqlite::{Connection, TransactionBehavior, params};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

/// The one account there is (see `docs/design-concept.md`: every row carries its account).
const ACCOUNT: i64 = 1;

/// Why a folder cannot be protected, or the settings not be used, in the person's language.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Fault {
    /// `KUREHA_DESK` is set and the folder's setting is not.
    Unset,
    /// The setting is no full path, or no text a rule can be given.
    NotAPath,
    NotThere(PathBuf),
    /// The folder holds what may not be refused to the model.
    TooWide(PathBuf, &'static str),
    /// The folder lies where the system's programs or the model children's own folders do.
    Within(PathBuf, &'static str),
    Name(PathBuf),
    Unlisted(PathBuf, String),
    SecondName(PathBuf),
}

impl Fault {
    /// What is wrong, and what to do about it.
    pub(crate) fn told(&self) -> (String, String) {
        match self {
            Fault::Unset => (
                "KUREHA_DESK が設定されていますが、KUREHA_DESK_DIR がありません".into(),
                "外の調べもの係のフォルダを、/ から始まるパスで KUREHA_DESK_DIR に書いてください"
                    .into(),
            ),
            Fault::NotAPath => (
                "KUREHA_DESK_DIR をフォルダのパスとして使えません".into(),
                "/ から始まるパスを、改行などの制御文字を入れずに書いてください".into(),
            ),
            Fault::NotThere(path) => (
                format!(
                    "KUREHA_DESK_DIR の {} に、フォルダがありません",
                    path.display()
                ),
                "調べもの係のフォルダを KUREHA_DESK_DIR に書いてください".into(),
            ),
            Fault::TooWide(path, held) => (
                format!(
                    "調べもの係のフォルダ {} は {held} を含むので、守るとモデルが動けません",
                    path.display()
                ),
                "調べもの係だけのフォルダを KUREHA_DESK_DIR に書いてください".into(),
            ),
            Fault::Within(path, place) => (
                format!(
                    "調べもの係のフォルダ {} は {place} の中にあるので、使えません",
                    path.display()
                ),
                "ほかの場所に作った、調べもの係だけのフォルダを KUREHA_DESK_DIR に書いてください"
                    .into(),
            ),
            Fault::Name(path) => (
                format!(
                    "調べもの係のフォルダ {} の名前には、確かに守れない文字（日本語など英数字でない文字か、\" \\ [ ] ^ のどれか）があります",
                    path.display()
                ),
                "フォルダの名前を英数字に変えてください".into(),
            ),
            Fault::Unlisted(path, error) => (
                format!(
                    "調べもの係のフォルダの {} の中を確かめられません（{error}）",
                    path.display()
                ),
                "本人が開けるようにしてください".into(),
            ),
            Fault::SecondName(path) => (
                format!(
                    "調べもの係のフォルダの {} には、フォルダの外にも名前（ハードリンク）があり、そこから読めてしまいます",
                    path.display()
                ),
                "外の名前を消してください".into(),
            ),
        }
    }
}

impl std::fmt::Display for Fault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (found, todo) = self.told();
        write!(f, "{found}。{todo}")?;
        match self {
            // The settings' faults stand alone; the others are a reason in the isolation's line.
            Fault::Unset => f.write_str(
                "。フォルダが分からないとモデルの子プロセスから守れないため、kureha bot を起動しません。",
            ),
            Fault::NotAPath => f.write_str("。kureha bot を起動しません。"),
            _ => Ok(()),
        }
    }
}

impl From<Fault> for io::Error {
    fn from(fault: Fault) -> io::Error {
        io::Error::other(fault.to_string())
    }
}

const CHANGED: &str = "調べもの係のフォルダの記録が、確かめている間に何度も変わりました。ほかに動いている kureha bot を止めてください";

const SYSTEM: &str = "システムのフォルダ";
/// Where the programs, libraries and devices lie that the proof at the start and any model need, on
/// either system. A folder refused above or in one of them would stop every later start.
const SYSTEM_FOLDERS: [&str; 14] = [
    "/System",
    "/bin",
    "/sbin",
    "/lib",
    "/lib64",
    "/usr/bin",
    "/usr/sbin",
    "/usr/lib",
    "/usr/lib64",
    "/usr/libexec",
    "/usr/share",
    "/dev",
    "/proc",
    "/sys",
];

/// What no folder may hold, each by every path that leads to it.
#[derive(Debug, Clone, Default)]
pub(crate) struct Kept(Vec<(&'static str, String)>);

impl Kept {
    /// From the settings `get` gives; a relative path is read from `root`.
    pub(crate) fn found(get: &dyn Fn(&str) -> Option<OsString>, root: &Path) -> Kept {
        let model = config::model_argv_by(get).ok().and_then(|argv| {
            // As the service would find it, which `kureha doctor` judges from another folder.
            let executable =
                |p: PathBuf| crate::doctor::find_executable(&p.to_string_lossy(), OsStr::new(""));
            // One given by its path is kept there also while it is missing: it may come back.
            if argv[0].contains('/') {
                return Some(root.join(&argv[0]));
            }
            let path = get("PATH").unwrap_or_default();
            std::env::split_paths(&path).find_map(|dir| executable(root.join(dir).join(&argv[0])))
        });
        // Without the setting launchd gives a service the folder a shell has too, systemd none.
        let temp = get("TMPDIR").map(PathBuf::from);
        let temp = temp.unwrap_or_else(|| match cfg!(target_os = "macos") {
            true => std::env::temp_dir(),
            false => "/tmp".into(),
        });
        let named = [
            ("ルート（/）", Some(PathBuf::from("/"))),
            ("ホームフォルダ", get("HOME").map(PathBuf::from)),
            ("一時フォルダ", Some(temp)),
            ("kureha のデータベース", store::db_path_by(get).ok()),
            (
                "Discord のトークンファイル",
                config::token_path_by(get).ok(),
            ),
            ("モデルのコマンド", model),
        ];
        let mut out = Vec::new();
        for (what, path) in named {
            let Some(path) = path.map(|p| root.join(p)) else {
                continue;
            };
            let mut places = BTreeSet::from([path.clone()]);
            if let Ok(end) = walk(&path) {
                places.extend(end.names);
                places.insert(end.path);
            }
            places.extend(path.canonicalize());
            out.extend(
                places
                    .iter()
                    .map(|p| (what, p.to_string_lossy().into_owned())),
            );
        }
        Kept(out)
    }

    /// Refuses `folder` when the rules that refuse it would refuse one of these too.
    pub(super) fn not_in(&self, folder: &Path) -> Result<(), Fault> {
        let text = folder.to_string_lossy();
        let refused = |fault: fn(PathBuf, &'static str) -> Fault, what: &'static str| {
            Err(fault(folder.to_path_buf(), what))
        };
        if let Some((what, _)) = self.0.iter().find(|(_, path)| covers(&text, path)) {
            return refused(Fault::TooWide, what);
        }
        if SYSTEM_FOLDERS.iter().any(|system| covers(&text, system)) {
            return refused(Fault::TooWide, SYSTEM);
        }
        if SYSTEM_FOLDERS.iter().any(|system| covers(system, &text)) {
            return refused(Fault::Within, SYSTEM);
        }
        // A child may read and write all of its work root, and a new root's place is emptied first.
        if text.split('/').any(is_a_work_root) {
            return refused(Fault::Within, "モデルの子プロセスの作業フォルダ");
        }
        Ok(())
    }
}

/// Whether `WorkRoot::make` may give this name, in any letter case, or the proof at the start: the
/// prefix, two numbers, and `-proof` for the folder beside the root.
fn is_a_work_root(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    let Some(rest) = name.strip_prefix(WORK_ROOT_PREFIX) else {
        return false;
    };
    let number = |n: &str| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit());
    rest.strip_suffix("-proof")
        .unwrap_or(rest)
        .split_once('-')
        .is_some_and(|(pid, k)| number(pid) && number(k))
}

/// Whether the rules that refuse `folder` refuse `other` too, as the pattern of `seatbelt.rs` takes
/// it: letters in any case, a part with a character outside ASCII as any part, and each of the marks
/// no pattern can hold as any character. The same on every system, so that a setting means the same.
fn covers(folder: &str, other: &str) -> bool {
    let plain = |p: &str| match p.strip_prefix(DATA_VOLUME) {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => rest.to_string(),
        _ => p.to_string(),
    };
    let (folder, other) = (plain(folder), plain(other));
    let mut rest = other.as_str();
    for part in folder.split('/').filter(|part| !part.is_empty()) {
        let Some(at) = rest.strip_prefix('/') else {
            return false;
        };
        if !part.is_ascii() {
            let end = at.find('/').unwrap_or(at.len());
            if end == 0 {
                return false;
            }
            rest = &at[end..];
            continue;
        }
        let mut chars = at.chars();
        for c in part.chars() {
            let same = |o: char| ANY_CHARACTER.contains(&c) || o.eq_ignore_ascii_case(&c);
            if !chars.next().is_some_and(same) {
                return false;
            }
        }
        rest = chars.as_str();
    }
    rest.is_empty() || rest.starts_with('/')
}

/// Whether the rules can hold this folder's own name and nothing beside it.
fn held_by_name(path: &Path) -> bool {
    let text = path.to_str().filter(|p| !p.chars().any(char::is_control));
    let own = path.file_name().and_then(OsStr::to_str);
    text.is_some() && own.is_some_and(|n| n.is_ascii() && !n.contains(ANY_CHARACTER))
}

/// Where `path` leads, when every name it goes by can be protected.
fn follow(path: &Path, kept: &Kept) -> io::Result<Result<End, Fault>> {
    let end = walk(path)?;
    for name in end.names.iter().chain([&end.path]) {
        if let Err(fault) = kept.not_in(name) {
            return Ok(Err(fault));
        }
        if !held_by_name(name) {
            return Ok(Err(Fault::Name(name.clone())));
        }
    }
    Ok(Ok(end))
}

/// What `kureha doctor` can say of the folder set, without a look inside: the fault, or whether the
/// folder is there. `Ok(None)` when there is neither setting.
pub(crate) fn judged(
    get: &dyn Fn(&str) -> Option<OsString>,
    root: &Path,
) -> Result<Option<bool>, Fault> {
    let desk = config::desk(get)?;
    let Some(dir) = desk.dir else {
        return Ok(None);
    };
    follow(&dir, &Kept::found(get, root))
        .unwrap_or_else(|e| Err(Fault::Unlisted(dir.clone(), e.to_string())))?;
    match opened(&dir) {
        Ok(()) => Ok(Some(true)),
        Err(Fault::NotThere(_)) if !desk.set => Ok(Some(false)),
        Err(fault) => Err(fault),
    }
}

/// Whether this user opens `path` as a folder, as it was given.
fn opened(path: &Path) -> Result<(), Fault> {
    match std::fs::read_dir(path) {
        Ok(_) => Ok(()),
        Err(e) if absent(&e) => Err(Fault::NotThere(path.to_path_buf())),
        Err(e) => Err(Fault::Unlisted(path.to_path_buf(), e.to_string())),
    }
}

/// The folders of one start: those the record knows and the one now set. With neither, nothing.
#[derive(Debug, Clone, Default)]
pub(super) struct DeskFolders {
    db: PathBuf,
    given: BTreeSet<PathBuf>,
    /// The folder now set, when `KUREHA_DESK` is: it must be there.
    needed: Option<PathBuf>,
}

/// Where the folders lead at one moment.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Names {
    /// The folders to refuse, by paths with no link in them.
    pub(super) folders: BTreeSet<PathBuf>,
    /// The paths of the record these come from, those just written among them.
    pub(super) known: BTreeSet<PathBuf>,
}

impl DeskFolders {
    /// Follows each path, and writes down each that the record does not have, before any rule is
    /// built: a folder in which the start then finds a fault stays refused with the setting gone.
    /// `shown` gives every place a folder is seen at, itself among them; each must be one that may
    /// be refused. Looks at the file system only where there is a path to follow.
    pub(super) fn resolve(&self, shown: impl Fn(&Path) -> BTreeSet<PathBuf>) -> io::Result<Names> {
        if self.given.is_empty() {
            return Ok(Names::default());
        }
        self.resolve_beside(&Kept::found(&var, &std::env::current_dir()?), shown)
    }

    /// The same, beside what `kept` holds. A path with a fault is not written, but keeps no other
    /// from being written: where that one leads now may be forgotten by the next start. Each is
    /// written before the next is looked at, which may hang until the start gives up.
    fn resolve_beside(
        &self,
        kept: &Kept,
        shown: impl Fn(&Path) -> BTreeSet<PathBuf>,
    ) -> io::Result<Names> {
        let one = |path: &Path| -> io::Result<End> {
            let end = follow(path, kept)??;
            for folder in end.names.iter().chain([&end.path]) {
                for place in shown(folder) {
                    kept.not_in(&place)?;
                }
            }
            Ok(end)
        };
        let said = |e: Error| io::Error::other(e.to_string());
        let mut conn = store::open(&self.db).map_err(said)?;
        let (mut out, mut wrong) = (Names::default(), None);
        for path in &self.given {
            match one(path) {
                Ok(end) => {
                    let known = BTreeSet::from([path.clone(), end.path.clone()]);
                    record(&mut conn, &known, Timestamp::now()).map_err(said)?;
                    out.known.extend(known);
                    out.folders.extend(end.names);
                    out.folders.insert(end.path);
                }
                Err(e) => wrong = wrong.or(Some(e)),
            }
        }
        wrong.map_or(Ok(out), Err)
    }

    /// Refuses a start whose `KUREHA_DESK` has no folder.
    pub(super) fn there(&self) -> io::Result<()> {
        Ok(self.needed.as_deref().map_or(Ok(()), opened)?)
    }
}

/// Builds the bot's isolation with `build`, which gives it with the paths of the record its rules
/// hold, and again when another start wrote one meanwhile. `cannot` makes the startup error.
pub(super) fn for_bot<T>(
    db: &Path,
    cannot: impl Fn(&str) -> Error,
    build: impl Fn(DeskFolders) -> Result<(T, BTreeSet<PathBuf>), Error>,
) -> Result<T, Error> {
    let conn = store::open(db)?;
    let Desk { set, dir } = match config::desk(&var) {
        Ok(desk) => desk,
        Err(fault) => {
            // Where the paths of the record lead now is written all the same; the bot stops anyway.
            let given = recorded(&conn)?;
            if !given.is_empty() {
                let db = db.to_path_buf();
                let _ = build(DeskFolders {
                    db,
                    given,
                    needed: None,
                });
            }
            return Err(Error::Config(fault.to_string()));
        }
    };
    for _ in 0..MAX_BUILDS {
        let mut given = recorded(&conn)?;
        given.extend(dir.clone());
        let (built, known) = build(DeskFolders {
            db: db.to_path_buf(),
            given,
            needed: dir.clone().filter(|_| set),
        })?;
        if recorded(&conn)?.is_subset(&known) {
            return Ok(built);
        }
    }
    Err(cannot(CHANGED))
}

/// A setting of the environment; one set to nothing is not given.
fn var(name: &str) -> Option<OsString> {
    std::env::var_os(name).filter(|v| !v.is_empty())
}

/// Every path ever written.
fn recorded(conn: &Connection) -> Result<BTreeSet<PathBuf>, Error> {
    let mut rows = conn.prepare("SELECT path FROM desk_folder WHERE account = ?1")?;
    let rows = rows.query_map([ACCOUNT], |r| r.get::<_, String>(0))?;
    Ok(rows
        .map(|r| r.map(PathBuf::from))
        .collect::<Result<_, _>>()?)
}

/// Writes down each of `paths` that is not there yet. They are text: `follow` refuses another.
fn record(conn: &mut Connection, paths: &BTreeSet<PathBuf>, at: Timestamp) -> Result<(), Error> {
    if paths.is_subset(&recorded(conn)?) {
        return Ok(());
    }
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    for path in paths {
        tx.execute(
            "INSERT INTO desk_folder (account, path, at) VALUES (?1, ?2, ?3)
             ON CONFLICT (path) DO NOTHING",
            params![ACCOUNT, path.to_string_lossy(), at.to_string()],
        )?;
    }
    Ok(tx.commit()?)
}

/// A regular file met in the folders: how many names it has, and those met.
struct Met {
    links: u64,
    names: BTreeSet<(u64, u64, OsString)>,
    path: PathBuf,
}

impl Names {
    /// Refuses a file in the folders that has a name outside them too, and a folder that cannot be
    /// listed, since a file in it may have one. `bound` says whether something is mounted at a
    /// path: such an entry is no name of the file it shows. A name outside is looked for twice, as
    /// the outside program may be at work.
    pub(super) fn refuse_names_outside(&self, bound: impl Fn(&Path) -> bool) -> io::Result<()> {
        if self.name_outside(&bound)?.is_some()
            && let Some(path) = self.name_outside(&bound)?
        {
            return Err(Fault::SecondName(path).into());
        }
        Ok(())
    }

    fn name_outside(&self, bound: &impl Fn(&Path) -> bool) -> io::Result<Option<PathBuf>> {
        let mut files: BTreeMap<(u64, u64), Met> = BTreeMap::new();
        self.each(|path, m| {
            if !m.is_file() {
                return Ok(true);
            }
            let met = files.entry((m.dev(), m.ino())).or_insert_with(|| Met {
                links: m.nlink(),
                names: BTreeSet::new(),
                path: path.to_path_buf(),
            });
            if !bound(path)
                && let (Some(dir), Some(name)) = (path.parent(), path.file_name())
                && let Ok(dir) = std::fs::metadata(dir)
            {
                met.names.insert((dir.dev(), dir.ino(), name.into()));
            }
            Ok(true)
        })?;
        let outside = files.into_values().find(|f| f.links > f.names.len() as u64);
        Ok(outside.map(|f| f.path))
    }

    /// Each folder there is, and one file in it, opened here once and closed unread, so that a
    /// refusal the throwaway child meets is the isolation's.
    pub(super) fn openable(&self) -> io::Result<Vec<PathBuf>> {
        let mut out = Vec::new();
        for folder in &self.folders {
            let opens = |p: &Path| std::fs::File::open(p).is_ok();
            let there = std::fs::symlink_metadata(folder);
            if !there.is_ok_and(|m| (m.is_dir() || m.is_file()) && opens(folder)) {
                continue;
            }
            out.push(folder.clone());
            let one = Names {
                folders: BTreeSet::from([folder.clone()]),
                known: BTreeSet::new(),
            };
            one.each(|path, m| {
                let found = m.is_file() && path != folder && opens(path);
                if found {
                    out.push(path.to_path_buf());
                }
                Ok(!found)
            })?;
        }
        Ok(out)
    }

    /// Gives `f` every entry of the folders, themselves among them, until `f` answers false. What
    /// went away meanwhile is passed over. Each path is listed once, but a folder that mounts show
    /// at two paths is listed at both: something else may be mounted in it at one of them. No link
    /// is followed, so this ends.
    fn each(
        &self,
        mut f: impl FnMut(&Path, &std::fs::Metadata) -> io::Result<bool>,
    ) -> io::Result<()> {
        let mut left: Vec<PathBuf> = self.folders.iter().cloned().collect();
        let mut listed = BTreeSet::new();
        while let Some(path) = left.pop() {
            let cannot = |e: io::Error| Fault::Unlisted(path.clone(), e.to_string());
            let m = match std::fs::symlink_metadata(&path) {
                Ok(m) => m,
                Err(e) if absent(&e) => continue,
                Err(e) => return Err(cannot(e).into()),
            };
            if !f(&path, &m)? {
                return Ok(());
            }
            if !m.is_dir() || !listed.insert(path.clone()) {
                continue;
            }
            let entries = match std::fs::read_dir(&path) {
                Ok(entries) => entries,
                Err(e) if absent(&e) => continue,
                Err(e) => return Err(cannot(e).into()),
            };
            for entry in entries {
                left.push(entry.map_err(cannot)?.path());
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Scratch {
            let d = std::env::temp_dir().join(format!("kureha-desk-{name}-{}", std::process::id()));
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

    fn names(folders: &[&Path]) -> Names {
        Names {
            folders: folders.iter().map(|p| p.to_path_buf()).collect(),
            known: BTreeSet::new(),
        }
    }

    #[test]
    fn a_folder_covers_what_its_rules_refuse() {
        for (folder, other) in [
            ("/", "/"),
            ("/", "/a"),
            ("/a/desk", "/a/desk"),
            ("/a/desk", "/a/desk/x"),
            ("/a/desk", "/A/Desk/x"),
            ("/a/調査/desk", "/a/tools/desk/model"),
            ("/a[1/desk", "/ax1/desk/x"),
            ("/System/Volumes/Data/a/desk", "/a/desk/x"),
        ] {
            assert!(covers(folder, other), "{folder} {other}");
        }
        for (folder, other) in [
            ("/a/desk", "/a"),
            ("/a/desk", "/a/desk-notes"),
            ("/a/desk", "/a/des"),
            ("/a/desk", "/"),
            ("/a/調査/desk", "/a/desk"),
            ("/a/調査/desk", "/a/tools/other/desk"),
        ] {
            assert!(!covers(folder, other), "{folder} {other}");
        }
    }

    #[test]
    fn a_folder_among_the_systems_or_the_childrens_own_is_refused() {
        let kept = Kept::default();
        for wide in ["/usr", "/bin", "/BIN", "/System", "/dev", "/usr/lib"] {
            let fault = kept.not_in(Path::new(wide)).unwrap_err();
            assert_eq!(fault, Fault::TooWide(wide.into(), SYSTEM));
        }
        for within in ["/usr/lib/desk", "/dev/shm/desk", "/System/Library/desk"] {
            let fault = kept.not_in(Path::new(within)).unwrap_err();
            assert_eq!(fault, Fault::Within(within.into(), SYSTEM));
        }
        for own in [
            "/t/kureha-isolated-1-0",
            "/t/Kureha-Isolated-12-3/a/desk",
            "/t/kureha-isolated-1-0-proof",
        ] {
            let fault = kept.not_in(Path::new(own)).unwrap_err();
            assert!(matches!(fault, Fault::Within(..)), "{own}: {fault}");
        }
        for good in [
            "/home/u/desk",
            "/usr/local/desk",
            "/System/Volumes/Data/w/desk",
            "/t/kureha-isolated-notes/desk",
            "/t/kureha-isolated-1/desk",
        ] {
            assert_eq!(kept.not_in(Path::new(good)), Ok(()));
        }
    }

    #[test]
    fn a_folder_shown_where_it_may_not_be_refused_is_not_written() {
        let dir = Scratch::new("shown");
        let (db, home, given) = (dir.0.join("db"), dir.0.join("home"), dir.0.join("desk"));
        std::fs::create_dir_all(&given).unwrap();
        let desk = |given: &[&Path]| DeskFolders {
            db: db.clone(),
            given: given.iter().map(|p| p.to_path_buf()).collect(),
            needed: None,
        };
        let kept = Kept(vec![(
            "ホームフォルダ",
            home.to_string_lossy().into_owned(),
        )]);
        let rows = || recorded(&store::open(&db).unwrap()).unwrap();
        // A mount shows the home there too.
        let shown = |p: &Path| match p == given {
            true => BTreeSet::from([p.to_path_buf(), home.clone()]),
            false => BTreeSet::from([p.to_path_buf()]),
        };
        let resolved = |given: &[&Path]| desk(given).resolve_beside(&kept, shown);
        let said = resolved(&[&given]).unwrap_err().to_string();
        assert!(said.contains("ホームフォルダ を含む"), "{said}");
        assert_eq!(rows(), BTreeSet::new());
        // It keeps no other path from being written, nor where that one leads.
        let (link, other) = (dir.0.join("link"), dir.0.join("other"));
        std::os::unix::fs::symlink(&other, &link).unwrap();
        resolved(&[&given, &link]).unwrap_err();
        assert_eq!(rows(), BTreeSet::from([link.clone(), other.clone()]));
        // Each is there before the next is looked at.
        let (first, second) = (dir.0.join("one"), dir.0.join("two"));
        let seen = |p: &Path| {
            assert!(p != second || rows().contains(&first));
            BTreeSet::from([p.to_path_buf()])
        };
        let known = desk(&[&first, &second])
            .resolve_beside(&kept, seen)
            .unwrap();
        assert_eq!(known.known, BTreeSet::from([first.clone(), second.clone()]));
        let rows = || &rows() - &known.known;
        // With the mount gone it is written too.
        let alone = |p: &Path| BTreeSet::from([p.to_path_buf()]);
        desk(&[&given]).resolve_beside(&kept, alone).unwrap();
        assert_eq!(rows(), BTreeSet::from([link, other, given.clone()]));
    }

    #[test]
    fn the_temp_folder_is_the_one_the_settings_give() {
        let get = |name: &str| (name == "TMPDIR").then(|| "/nowhere/desk/tmp".into());
        let kept = Kept::found(&get, Path::new("/"));
        let desk = Path::new("/nowhere/desk");
        let fault = Fault::TooWide(desk.into(), "一時フォルダ");
        assert_eq!(kept.not_in(desk), Err(fault));
        let kept = Kept::found(&|_| None, Path::new("/"));
        assert_eq!(kept.not_in(desk), Ok(()));
    }

    #[test]
    fn the_models_command_is_looked_for_from_the_folder_the_bot_runs_in() {
        use std::os::unix::fs::PermissionsExt;
        let dir = Scratch::new("command");
        let desk = dir.0.join("desk");
        std::fs::create_dir_all(&desk).unwrap();
        std::fs::write(desk.join("model"), "#!/bin/sh\n").unwrap();
        let mode = std::fs::Permissions::from_mode(0o755);
        std::fs::set_permissions(desk.join("model"), mode).unwrap();
        for (command, path) in [
            ("desk/model", "/nowhere"),
            ("model", "/nowhere:desk"),
            ("desk/not-there-now", "/nowhere"),
        ] {
            let get = |name: &str| match name {
                "KUREHA_MODEL" => Some(format!("[\"{command}\"]").into()),
                "PATH" => Some(path.into()),
                _ => None,
            };
            let fault = Kept::found(&get, &dir.0).not_in(&desk).unwrap_err();
            assert_eq!(fault, Fault::TooWide(desk.clone(), "モデルのコマンド"));
        }
    }

    #[test]
    fn a_name_counts_once_and_one_outside_is_found() {
        let dir = Scratch::new("names");
        let desk = dir.0.join("desk");
        let sub = desk.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(desk.join("a"), "a").unwrap();
        std::fs::hard_link(desk.join("a"), sub.join("b")).unwrap();
        // Both names are inside, also when the folders overlap.
        for folders in [&[&*desk][..], &[&*desk, &*sub]] {
            names(folders).refuse_names_outside(|_| false).unwrap();
        }
        let said = |n: &Names, bound: &dyn Fn(&Path) -> bool| {
            n.refuse_names_outside(bound).unwrap_err().to_string()
        };
        assert!(said(&names(&[&sub]), &|_| false).contains("ハードリンク"));
        // `sub/b` shows the file by a mount: then the second name is another, outside.
        let bound = sub.join("b");
        assert!(said(&names(&[&desk]), &|p| p == bound).contains("ハードリンク"));
        names(&[&dir.0.join("none")])
            .refuse_names_outside(|_| false)
            .unwrap();
    }

    #[test]
    fn the_proof_gets_the_folder_and_one_file_of_it() {
        let dir = Scratch::new("openable");
        let desk = dir.0.join("desk");
        std::fs::create_dir_all(desk.join("sub")).unwrap();
        assert_eq!(
            names(&[&desk]).openable().unwrap(),
            vec![desk.clone()] as Vec<PathBuf>
        );
        std::fs::write(desk.join("sub/x"), "x").unwrap();
        assert_eq!(
            names(&[&desk, &dir.0.join("none")]).openable().unwrap(),
            [desk.clone(), desk.join("sub/x")]
        );
    }

    #[test]
    fn a_path_is_written_once_and_another_starts_row_is_seen() {
        let dir = Scratch::new("rows");
        let db = dir.0.join("db");
        let mut conn = store::open(&db).unwrap();
        let paths = |of: &[&str]| of.iter().map(PathBuf::from).collect::<BTreeSet<_>>();
        for _ in 0..2 {
            record(&mut conn, &paths(&["/a", "/b"]), Timestamp::now()).unwrap();
        }
        record(&mut conn, &paths(&["/b", "/c"]), Timestamp::now()).unwrap();
        assert_eq!(recorded(&conn).unwrap(), paths(&["/a", "/b", "/c"]));
        let n: i64 = conn
            .query_row("SELECT count(*) FROM desk_folder", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 3);

        // Another start writes a path while the first build runs: it is built again, with it.
        let built = std::cell::RefCell::new(Vec::new());
        let got = for_bot(
            &db,
            |e| Error::Config(e.into()),
            |desk| {
                built.borrow_mut().push(desk.given.clone());
                if built.borrow().len() == 1 {
                    let mut other = store::open(&db)?;
                    record(&mut other, &paths(&["/d"]), Timestamp::now())?;
                }
                Ok(((), desk.given))
            },
        );
        got.unwrap();
        assert_eq!(
            *built.borrow(),
            [paths(&["/a", "/b", "/c"]), paths(&["/a", "/b", "/c", "/d"])]
        );
        // One that never settles ends.
        let never = for_bot(
            &db,
            |e| Error::Config(e.into()),
            |_| Ok(((), BTreeSet::new())),
        );
        assert!(never.unwrap_err().to_string().contains(CHANGED));
    }
}
