//! The folder of the outside program that looks into questions ("the desk" of
//! `docs/outside-job.md`), which the model children are refused with all that is in it or made in
//! it later (kureha#317). `KUREHA_DESK_DIR` names it. Built on every system; `isolate.rs` and
//! `isolate_macos.rs` hold the folders with their own means, and the proof at the start tries each.
//!
//! The folders that programs outside put what they fetched in (`config::fetched_into`, kureha#441) go
//! the same way: today those of `KUREHA_MAIL_DIR` and that of the file of `KUREHA_CALENDAR`. All below holds for them too, but that none of them
//! has to be there, that the check code is the desk's alone, and that no key is spoken of.
//!
//! Every path ever given stays refused, also with the setting gone: at each start, before the rules
//! are built, the path as given and the folder it leads to with every link followed are written into
//! the table `desk_folder`, whose rows nothing changes or removes. So are the places where the paths
//! of the table lead by then. A folder that could never be let go of again without harm is refused
//! instead, and not written: one that holds what the model needs or what kureha is made of, and one
//! whose own name the macOS rule could only take as any name (`any_case` in `seatbelt.rs`).
//!
//! When a folder cannot be kept from the model and nothing else is wrong, the bot starts and starts
//! no model child in that run (`for_bot_or_no_model`, kureha#335); `no_model.rs` tells the person.
//!
//! What this does not cover:
//! - a copy of a file elsewhere; a hard link to one made while kureha runs (with one that is there
//!   at the start no model runs); a link inside the folder to a file outside it: that file is not
//!   in the folder;
//! - the time before kureha was first given the folder. That includes a second kureha that already
//!   runs on the same record when this one is given it;
//! - a start that cannot write the folder down. The write is a start's first act (`note`,
//!   kureha#341), before any setting that may end it, so what is left is: the record cannot be found,
//!   opened or written; on Linux the mount table cannot be read; the folder's own path hangs or cannot
//!   be followed; `HOME` is not set, or a place no folder may hold hangs; as many paths of the record
//!   hang as threads could be started (8 at most), for those after them; no thread can be started; the
//!   settings never reach kureha; the process is killed first. No model child runs in such a start.
//!   When the setting is taken away, or a link turned again, before the next start that writes, a
//!   model child can read all of the folder nobody wrote down. The start says when the folder is known
//!   and, but for one that hangs on the record or is killed, when it could not be written;
//!   `kureha doctor` says on its `desk folder` line whether it is known. No key belongs in the folder
//!   before both say so with one check code (`README.md`, "The outside program's folder");
//! - a link turned twice with no start in between: nobody saw the folder in the middle;
//! - a model command that is not known at the start (`KUREHA_MODEL` missing or unreadable, or a bare
//!   name that is not on `PATH`): its folder may be written down as the outside program's, and no
//!   start has a model once the command is known, until it is moved out of it. The same goes for the
//!   token, the temp folder, the DB and the home when their settings are wrong at a start;
//! - a folder refused as too wide or by its name: it is not written, so with the setting taken away
//!   kureha does not know it;
//! - another record (another `KUREHA_DB`, or an old copy put back), which does not know the folders
//!   written since;
//! - a link on the way to the folder turned while kureha runs: known at the next start;
//! - the folder moved elsewhere: the record holds paths, so no start finds it at its new place until a
//!   setting names that;
//! - on Linux, a file or folder that was there at the start directly in a folder above a protected
//!   one, and is moved into this folder later: it keeps the reading it was granted (the gap accepted
//!   for the keys, kureha#272);
//! - on macOS, the folder made while kureha runs under a name with one of the few characters outside
//!   ASCII that open by an ASCII name (listed in `src/makiba/keys.rs`).

use super::config::{self, Desk};
use super::isolate::Isolation;
use super::no_model::Why;
use super::path_walk::{End, MAX_BUILDS, absent, walk};
use super::seatbelt::{ANY_CHARACTER, DATA_VOLUME};
use super::workroot::{PREPARE_DEADLINE, WORK_ROOT_PREFIX, within};
use crate::{Error, store};

use jiff::Timestamp;
use jiff::tz::TimeZone;
use rusqlite::{Connection, OpenFlags, TransactionBehavior, params};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::ffi::{OsStr, OsString};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Instant;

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
    /// The proof's child opened something of the folders, and no other protected file.
    Opened,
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
                    "モデルに読ませないフォルダ {} は {held} を含むので、守るとモデルが動けません",
                    path.display()
                ),
                "KUREHA_MAIL_DIR にはメールだけのフォルダを、KUREHA_DESK_DIR には調べもの係だけのフォルダを書いてください。KUREHA_CALENDAR のファイルは、予定だけの専用のフォルダに移し、そのファイルの場所を書いてください"
                    .into(),
            ),
            Fault::Within(path, place) => (
                format!(
                    "モデルに読ませないフォルダ {} は {place} の中にあるので、使えません",
                    path.display()
                ),
                "ほかの場所に作った専用のフォルダを、KUREHA_MAIL_DIR か KUREHA_DESK_DIR に書いてください。KUREHA_CALENDAR のファイルは、予定だけの専用のフォルダに移し、そのファイルの場所を書いてください"
                    .into(),
            ),
            Fault::Name(path) => (
                format!(
                    "モデルに読ませないフォルダ {} の名前には、確かに守れない文字（日本語など英数字でない文字か、\" \\ [ ] ^ のどれか）があります",
                    path.display()
                ),
                "フォルダの名前を英数字に変え、設定も直してください".into(),
            ),
            Fault::Unlisted(path, error) => (
                format!(
                    "モデルに読ませないフォルダの {} の中を確かめられません（{error}）",
                    path.display()
                ),
                "本人が開けるようにしてください".into(),
            ),
            Fault::SecondName(path) => (
                format!(
                    "モデルに読ませないフォルダの {} には、フォルダの外にも名前（ハードリンク）があり、そこから読めてしまいます",
                    path.display()
                ),
                "外の名前を消してください".into(),
            ),
            Fault::Opened => (
                "隔離した試しの子プロセスが、読ませないはずのフォルダを開けました".into(),
                "フォルダが別の場所からも見えていないか（マウントや共有）を確かめてください".into(),
            ),
        }
    }

    /// The reason the person is told (kureha#335). `recorded`: the folder is one of the record, which
    /// is followed at every start whatever the setting says, so its repair is another one.
    fn why(&self, recorded: bool) -> Why {
        match (self, recorded) {
            (Fault::Unset, _) => Why::Unset,
            (Fault::NotAPath, _) => Why::NotAPath,
            (Fault::NotThere(_), _) => Why::NotThere,
            (Fault::TooWide(..), false) => Why::TooWide,
            (Fault::TooWide(..), true) => Why::TooWideRecorded,
            (Fault::Within(..), false) => Why::Within,
            (Fault::Within(..), true) => Why::WithinRecorded,
            (Fault::Name(_), false) => Why::Name,
            (Fault::Name(_), true) => Why::NameRecorded,
            (Fault::Unlisted(..), _) => Why::Unlisted,
            (Fault::SecondName(_), _) => Why::SecondName,
            (Fault::Opened, _) => Why::Opened,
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

/// A fault as an `io::Error` carries it through the steps of a start.
#[derive(Debug)]
struct Found {
    fault: Fault,
    /// The folder is one of the record.
    recorded: bool,
}

impl std::fmt::Display for Found {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.fault.fmt(f)
    }
}

impl std::error::Error for Found {}

impl From<Fault> for io::Error {
    fn from(fault: Fault) -> io::Error {
        io::Error::other(Found {
            fault,
            recorded: false,
        })
    }
}

/// `e`, met on the way of a path of the record.
fn of_the_record(mut e: io::Error) -> io::Error {
    if let Some(found) = e.get_mut().and_then(|e| e.downcast_mut::<Found>()) {
        found.recorded = true;
    }
    e
}

/// The reason the person is told of `e`.
fn why(e: &io::Error) -> Why {
    e.get_ref()
        .and_then(|e| e.downcast_ref::<Found>())
        .map_or(Why::Unproven, |found| found.fault.why(found.recorded))
}

const CHANGED: &str = "モデルに読ませないフォルダの記録が、確かめている間に何度も変わりました。ほかに動いている kureha bot を止めてください";

// What the first act of a start says (`note`), in the person's language. None holds the folder's path
// but a fault, which names it as the start's own line does.
const KNOWN: &str = "調べもの係のフォルダは、この kureha の記録にあります（照合番号 {code}）。この行は {at} に起動したプロセス {process} のものです。";
const NOT_NOTED: &str = "調べもの係のフォルダを記録できませんでした：{reason}。kureha doctor の desk folder の行が ok になるまで、そこに鍵を置かないでください。";
const FETCHED_NOT_NOTED: &str = "メールや予定のフォルダ（KUREHA_MAIL_DIR、KUREHA_CALENDAR）の全部または一部を、モデルに読ませないフォルダとして記録できませんでした：{reason}。記録できないうちにこれらの設定を消したり変えたりすると、モデルの子プロセスがそのフォルダの中を読めます。";
const NO_HOME: &str = "HOME が設定されていないため、モデルに読ませないフォルダがホームフォルダを含まないか確かめられません。HOME を設定してください";
const KEPT_NOT_FOUND: &str = "モデルに読ませないフォルダに含めてはいけない場所（ホームフォルダなど）を、時間内に確かめられませんでした";
const NO_THREAD: &str = "モデルに読ませないフォルダを確かめるスレッドを作れませんでした（{error}）";
const NOT_FOLLOWED: &str =
    "時間内に確かめられなかったフォルダが {n} 個あります（応答しないディスクなど）";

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
        // A child may read and write all of its work root.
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
    // The record holds text, also of a path whose odd part is a link and leads elsewhere.
    let text = path.to_str();
    if text.is_none_or(|p| p.chars().any(char::is_control)) {
        return Ok(Err(Fault::Name(path.to_path_buf())));
    }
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

/// The same, when no place `shown` gives for the folder is one that may not be refused.
fn placed(
    path: &Path,
    kept: &Kept,
    shown: &impl Fn(&Path) -> BTreeSet<PathBuf>,
) -> io::Result<End> {
    let end = follow(path, kept)??;
    for folder in end.names.iter().chain([&end.path]) {
        for place in shown(folder) {
            kept.not_in(&place)?;
        }
    }
    Ok(end)
}

/// What no folder of this process may hold. Without `HOME` the home is not known, and a folder
/// written down could be the home itself, for good.
fn kept_now() -> io::Result<Kept> {
    if var("HOME").is_none() {
        return Err(io::Error::other(NO_HOME));
    }
    Ok(Kept::found(&var, &std::env::current_dir()?))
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

/// The faults `kureha doctor` finds in the folders mail is fetched into, without a look inside. One that
/// is not there has none. Doctor does not judge the calendar's folder yet.
pub(crate) fn fetched_faults(get: &dyn Fn(&str) -> Option<OsString>, root: &Path) -> Vec<Fault> {
    let kept = Kept::found(get, root);
    let fault = |path: &PathBuf| {
        let found = follow(path, &kept);
        found
            .unwrap_or_else(|e| Err(Fault::Unlisted(path.clone(), e.to_string())))
            .err()
    };
    let paths = config::mail_into(get, root);
    paths.iter().filter_map(fault).collect()
}

/// The folders things are fetched into, by this process's settings. A folder this process cannot
/// say where it is leaves a relative path, which `walk` then gives an error for.
fn fetched_now() -> Vec<PathBuf> {
    config::fetched_into(&var, &std::env::current_dir().unwrap_or_default())
}

/// Whether this user opens `path` as a folder, as it was given.
fn opened(path: &Path) -> Result<(), Fault> {
    match std::fs::read_dir(path) {
        Ok(_) => Ok(()),
        Err(e) if absent(&e) => Err(Fault::NotThere(path.to_path_buf())),
        Err(e) => Err(Fault::Unlisted(path.to_path_buf(), e.to_string())),
    }
}

/// The folders of one start: those the record knows and those now set. With neither, nothing.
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
        self.resolve_beside(&kept_now()?, shown)
    }

    /// The same, beside what `kept` holds. A path with a fault is not written, but keeps no other
    /// from being written: where that one leads now may be forgotten by the next start. Each is
    /// written before the next is looked at, which may hang until the start gives up.
    fn resolve_beside(
        &self,
        kept: &Kept,
        shown: impl Fn(&Path) -> BTreeSet<PathBuf>,
    ) -> io::Result<Names> {
        let said = |e: Error| io::Error::other(e.to_string());
        let mut conn = store::open(&self.db).map_err(said)?;
        let rows = recorded(&conn).map_err(said)?;
        let (mut out, mut wrong) = (Names::default(), None);
        for path in &self.given {
            match placed(path, kept, &shown) {
                Ok(end) => {
                    let known = BTreeSet::from([path.clone(), end.path.clone()]);
                    record(&mut conn, &known, Timestamp::now()).map_err(said)?;
                    out.known.extend(known);
                    out.folders.extend(end.names);
                    out.folders.insert(end.path);
                }
                Err(e) if rows.contains(path) => wrong = wrong.or(Some(of_the_record(e))),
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

/// What came of the isolation of a start (kureha#335).
#[derive(Debug)]
pub enum ForBot<T = Isolation> {
    /// It holds every folder: the model runs under it.
    Model(T),
    /// The folders alone stand in the way: the bot goes on, and starts no model child in this run.
    NoModel {
        why: Why,
        /// The reason in detail, for the log alone: it may name the folder's path.
        said: String,
        /// makiba's person key, as an isolation without the folders protects it.
        person_key: Option<PathBuf>,
    },
}

/// Why a start has no isolation that holds every folder.
struct Failed {
    /// What a start that ends of it says.
    error: Error,
    why: Why,
    /// The reason alone.
    said: String,
    /// The settings or the record name a folder, or the settings are at fault.
    at_stake: bool,
}

impl Failed {
    /// The record itself does not open or read: that ends a start whatever the folders are.
    fn record(error: impl Into<Error>) -> Failed {
        let error = error.into();
        Failed {
            why: Why::Unproven,
            said: error.to_string(),
            error,
            at_stake: false,
        }
    }
}

/// Builds the bot's isolation with `build`, which gives it with the paths of the record its rules
/// hold, and again when another start wrote one meanwhile. `cannot` makes the startup error.
pub(super) fn for_bot<T>(
    db: &Path,
    cannot: impl Fn(&str) -> Error,
    build: impl Fn(DeskFolders) -> io::Result<(T, BTreeSet<PathBuf>)>,
) -> Result<T, Error> {
    with_folders(db, &cannot, &build).map_err(|failed| failed.error)
}

/// The same, but where the folders alone stand in the way the answer is `ForBot::NoModel`. That is
/// known by building once more without them, which must hold: what else is wrong still ends the
/// start. This second isolation goes no further than here; `person_key` takes makiba's person key
/// out of it.
pub(super) fn for_bot_or_no_model<T>(
    db: &Path,
    cannot: impl Fn(&str) -> Error,
    build: impl Fn(DeskFolders) -> io::Result<(T, BTreeSet<PathBuf>)>,
    person_key: impl Fn(&T) -> Option<PathBuf>,
) -> Result<ForBot<T>, Error> {
    let failed = match with_folders(db, &cannot, &build) {
        Ok(built) => return Ok(ForBot::Model(built)),
        Err(failed) if failed.at_stake => failed,
        Err(failed) => return Err(failed.error),
    };
    let (without, _) = build(DeskFolders::default()).map_err(|e| cannot(&e.to_string()))?;
    Ok(ForBot::NoModel {
        why: failed.why,
        said: failed.said,
        person_key: person_key(&without),
    })
}

fn with_folders<T>(
    db: &Path,
    cannot: &impl Fn(&str) -> Error,
    build: &impl Fn(DeskFolders) -> io::Result<(T, BTreeSet<PathBuf>)>,
) -> Result<T, Failed> {
    let conn = store::open(db).map_err(Failed::record)?;
    let fetched = fetched_now();
    let Desk { set, dir } = match config::desk(&var) {
        Ok(desk) => desk,
        Err(fault) => {
            // The other folders set, and where the paths of the record lead now, are written all
            // the same.
            let mut given = recorded(&conn).map_err(Failed::record)?;
            given.extend(fetched);
            if !given.is_empty() {
                let db = db.to_path_buf();
                let _ = build(DeskFolders {
                    db,
                    given,
                    needed: None,
                });
            }
            let (found, todo) = fault.told();
            return Err(Failed {
                error: Error::Config(fault.to_string()),
                why: fault.why(false),
                said: format!("{found}。{todo}"),
                at_stake: true,
            });
        }
    };
    let failed = |e: io::Error, at_stake: bool| Failed {
        error: cannot(&e.to_string()),
        why: why(&e),
        said: e.to_string(),
        at_stake,
    };
    for _ in 0..MAX_BUILDS {
        let mut given = recorded(&conn).map_err(Failed::record)?;
        given.extend(dir.iter().chain(&fetched).cloned());
        let at_stake = !given.is_empty();
        let (built, known) = build(DeskFolders {
            db: db.to_path_buf(),
            given,
            needed: dir.clone().filter(|_| set),
        })
        .map_err(|e| failed(e, at_stake))?;
        if recorded(&conn).map_err(Failed::record)?.is_subset(&known) {
            return Ok(built);
        }
    }
    Err(failed(io::Error::other(CHANGED), true))
}

/// What `note` could not write down, by whose words say it.
#[derive(Debug, Default)]
struct Wrong {
    /// Of the desk's folder.
    desk: Vec<String>,
    /// Of the folders things are fetched into.
    fetched: Vec<String>,
}

impl Wrong {
    /// `why`, of the folders set in general or of a path of the record, which does not say whose it
    /// was: said in the words of each kind that is set, and in the desk's when none is.
    fn of_all(&mut self, why: &str, desk: bool, fetched: bool) {
        if desk || !fetched {
            put(&mut self.desk, why);
        }
        if fetched {
            put(&mut self.fetched, why);
        }
    }

    #[cfg(test)]
    fn is_empty(&self) -> bool {
        self.desk.is_empty() && self.fetched.is_empty()
    }
}

/// Adds `why` to `to`, once.
fn put(to: &mut Vec<String>, why: &str) {
    if !to.iter().any(|w| w == why) {
        to.push(why.to_string());
    }
}

/// The first act of a start (kureha#341), before any setting that may end it is read: writes down
/// the folders now set and where each path of the record leads, so that a start that then stops
/// leaves none of them unknown. Gives what to say, and never ends the start: `for_bot` does that.
/// With no folder set and none in the record it makes, changes and says nothing.
///
/// `shown` makes the function `resolve` takes. The file system is looked at on other threads, which
/// hand back what they found; this one alone writes, and not after the deadline: a row written
/// later could be missing from the rules of the bot that runs by then.
pub(super) fn note<S>(shown: impl FnOnce() -> io::Result<S> + Send + 'static) -> Vec<String>
where
    S: Fn(&Path) -> BTreeSet<PathBuf> + Send + Sync + 'static,
{
    // A fault of the settings gives no folder. `for_bot` says it.
    let dir = config::desk(&var).ok().and_then(|desk| desk.dir);
    let (desk, fetched) = (dir.is_some(), !fetched_now().is_empty());
    let db = store::db_path();
    if !desk && !fetched {
        let rows = db.as_ref().ok().and_then(|db| look(db).ok().flatten());
        if rows.is_none_or(|look| look.rows.is_empty()) {
            return Vec::new();
        }
    }
    let (known, wrong) = match db.and_then(|db| note_in(&db, dir, shown)) {
        Ok(noted) => noted,
        Err(e) => {
            let mut wrong = Wrong::default();
            wrong.of_all(&e.to_string(), desk, fetched);
            (None, wrong)
        }
    };
    // Which start the line is of: the log keeps those of starts that are over.
    let known = known.map(|code| {
        let at = TimeZone::system().to_datetime(Timestamp::now());
        let at = at.strftime("%Y-%m-%d %H:%M:%S").to_string();
        let known = KNOWN.replace("{code}", &code).replace("{at}", &at);
        known.replace("{process}", &std::process::id().to_string())
    });
    let said = |line: &str, why: Vec<String>| {
        (!why.is_empty()).then(|| line.replace("{reason}", &why.join("、")))
    };
    let desk = said(NOT_NOTED, wrong.desk);
    let fetched = said(FETCHED_NOT_NOTED, wrong.fetched);
    known.into_iter().chain(desk).chain(fetched).collect()
}

/// Writes down the desk's folder `dir`, the folders things are fetched into and where the record's
/// paths lead. The check code of `dir`, when it opens and the record knows it, and what went wrong.
fn note_in<S>(
    db: &Path,
    dir: Option<PathBuf>,
    shown: impl FnOnce() -> io::Result<S> + Send + 'static,
) -> Result<(Option<String>, Wrong), Error>
where
    S: Fn(&Path) -> BTreeSet<PathBuf> + Send + Sync + 'static,
{
    if let Some(folder) = db.parent() {
        std::fs::create_dir_all(folder)?;
    }
    let mut conn = store::open(db)?;
    let fetched = fetched_now();
    let mut paths: Vec<PathBuf> = dir.iter().cloned().collect();
    for path in fetched.iter().cloned().chain(recorded(&conn)?) {
        if !paths.contains(&path) {
            paths.push(path);
        }
    }
    let until = Instant::now() + PREPARE_DEADLINE;
    let first = || Ok(kept_now().and_then(|kept| Ok((kept, shown()?))));
    let (kept, shown) = within(PREPARE_DEADLINE / 2, first)
        .unwrap_or_else(|_| Err(io::Error::other(KEPT_NOT_FOUND)))?;
    let set = dir.clone();
    let of = db.to_path_buf();
    let one = move |path: &Path| {
        let end = placed(path, &kept, &shown)?;
        let opens = set.as_deref() == Some(path) && opened(path).is_ok();
        let code = opens.then(|| code(path, &end.path, &of));
        Ok((end, code))
    };
    let (mut known, mut wrong) = (None, Wrong::default());
    let (desk_set, fetched_set) = (dir.is_some(), !fetched.is_empty());
    let left = each_beside(paths, until, &mut spawn, one, |path, found| {
        let is_desk = dir.as_deref() == Some(path);
        let is_fetched = fetched.iter().any(|p| p == path);
        let mut say = |why: String| match is_desk || is_fetched {
            true => wrong.of_all(&why, is_desk, is_fetched),
            false => wrong.of_all(&why, desk_set, fetched_set),
        };
        let (end, code) = match found {
            Ok(found) => found,
            Err(e) => return say(e.to_string()),
        };
        let both = BTreeSet::from([path.to_path_buf(), end.path]);
        if let Err(e) = record(&mut conn, &both, Timestamp::now()) {
            return say(e.to_string());
        }
        match code {
            Some(Ok(code)) => known = Some(code),
            Some(Err(e)) => say(e.to_string()),
            None => {}
        }
    })?;
    if left > 0 {
        let why = NOT_FOLLOWED.replace("{n}", &left.to_string());
        wrong.of_all(&why, desk_set, fetched_set);
    }
    Ok((known, wrong))
}

/// The most threads that follow paths at once.
const LOOKERS: usize = 8;

type Job = Box<dyn FnOnce() + Send>;

fn spawn(job: Job) -> io::Result<()> {
    let named = std::thread::Builder::new().name("kureha-desk".into());
    named.spawn(job).map(drop)
}

/// Runs `one` for each path, in this order, on at most `LOOKERS` threads that `spawn` starts, and
/// hands each result to `found` on this thread as it comes. Gives how many had not ended at
/// `until`: they are left to themselves, and what they find is dropped. One that hangs keeps no
/// other from its turn while fewer hang than threads were started. An error when none was.
fn each_beside<T: Send + 'static>(
    paths: Vec<PathBuf>,
    until: Instant,
    spawn: &mut dyn FnMut(Job) -> io::Result<()>,
    one: impl Fn(&Path) -> io::Result<T> + Send + Sync + 'static,
    mut found: impl FnMut(&Path, io::Result<T>),
) -> io::Result<usize> {
    let mut left = paths.len();
    let (tx, rx) = mpsc::channel();
    let shared = Arc::new((Mutex::new(VecDeque::from(paths)), one));
    for started in 0..left.min(LOOKERS) {
        let (shared, tx) = (shared.clone(), tx.clone());
        let job = move || {
            let next = || {
                let path = shared.0.lock().ok()?.pop_front();
                path.filter(|_| Instant::now() < until)
            };
            while let Some(path) = next() {
                let result = (shared.1)(&path);
                // Nobody listens any more: the rest is not looked at.
                if tx.send((path, result)).is_err() {
                    return;
                }
            }
        };
        match spawn(Box::new(job)) {
            Ok(()) => {}
            Err(e) if started == 0 => {
                let why = NO_THREAD.replace("{error}", &e.to_string());
                return Err(io::Error::other(why));
            }
            Err(_) => break,
        }
    }
    drop(tx);
    while left > 0 {
        let wait = until.saturating_duration_since(Instant::now());
        let Ok((path, result)) = rx.recv_timeout(wait) else {
            break;
        };
        // With no time left, `recv_timeout` still gives what waits in the queue.
        if Instant::now() >= until {
            break;
        }
        left -= 1;
        found(&path, result);
    }
    Ok(left)
}

/// Eight digits that are the same for the same folder in the same record, within one build of
/// kureha: the start's line and doctor's show them, so that the person sees that both speak of one
/// folder. By the paths and by what is there: another folder or record put at the same path gives
/// another number. A guard against a mix-up, not a secret.
fn code(dir: &Path, end: &Path, db: &Path) -> io::Result<String> {
    let there = |path: &Path| std::fs::metadata(path).map(|m| (m.dev(), m.ino()));
    let mut hasher = DefaultHasher::new();
    (dir, end, db.canonicalize()?).hash(&mut hasher);
    (there(end)?, there(db)?).hash(&mut hasher);
    Ok(format!("{:08x}", hasher.finish() as u32))
}

/// The record as it is, for a look that makes, migrates and changes nothing.
struct Look {
    version: i64,
    rows: BTreeSet<PathBuf>,
}

/// `None` when there is no record at `db`, or one that never had the table.
fn look(db: &Path) -> Result<Option<Look>, Error> {
    if !db.is_file() {
        return Ok(None);
    }
    let conn = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let there = "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = 'desk_folder'";
    if conn.query_row(there, [], |r| r.get::<_, i64>(0))? == 0 {
        return Ok(None);
    }
    Ok(Some(Look {
        version: conn.pragma_query_value(None, "user_version", |r| r.get(0))?,
        rows: recorded(&conn)?,
    }))
}

/// The folder some settings name, as `kureha doctor` finds it in the record they name.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Seen {
    /// The setting as given, and the record's path: together they say which row is meant.
    dir: OsString,
    db: Option<PathBuf>,
    /// The check code when a later start on this record knows the folder: it opens now, and the
    /// path as set and the folder it leads to are both rows of a record this kureha can use.
    pub(crate) code: Option<String>,
}

/// `None` when `get` gives no `KUREHA_DESK_DIR`. A relative path is read from `root`.
pub(crate) fn seen(get: &dyn Fn(&str) -> Option<OsString>, root: &Path) -> Option<Seen> {
    let given = get("KUREHA_DESK_DIR")?;
    let db = store::db_path_by(get).ok().map(|db| root.join(db));
    let known = |db: &Path| -> Option<String> {
        let dir = config::desk(get).ok()?.dir?;
        opened(&dir).ok()?;
        let look = look(db).ok()??;
        let end = walk(&dir).ok()?.path;
        let usable = look.version <= store::SCHEMA_VERSION;
        let rows = look.rows.contains(&dir) && look.rows.contains(&end);
        (usable && rows).then(|| code(&dir, &end, db).ok())?
    };
    let code = db.as_deref().and_then(known);
    let db = db.map(|db| db.canonicalize().unwrap_or(db));
    Some(Seen {
        dir: given,
        db,
        code,
    })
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

    // kureha#441: the proof tries what these name, so it finds a child that can read a mail.
    #[test]
    fn the_proof_gets_the_mail_folders_and_a_mail_also_behind_a_link() {
        let dir = Scratch::new("fetched");
        let (inbox, away) = (dir.0.join("inbox"), dir.0.join("away"));
        for folder in [&inbox, &away] {
            std::fs::create_dir_all(folder.join("new")).unwrap();
            std::fs::write(folder.join("new/1"), "made up").unwrap();
        }
        std::os::unix::fs::symlink(&away, inbox.join("cur")).unwrap();
        let get = |name: &str| (name == "KUREHA_MAIL_DIR").then(|| "inbox".into());
        let given = config::fetched_into(&get, &dir.0);
        let desk = DeskFolders {
            db: dir.0.join("db"),
            given: given.into_iter().collect(),
            needed: None,
        };
        let alone = |p: &Path| BTreeSet::from([p.to_path_buf()]);
        let names = desk.resolve_beside(&Kept::default(), alone).unwrap();
        let tried = names.openable().unwrap();
        for path in [&inbox, &away] {
            assert!(tried.contains(path), "{tried:?}");
            assert!(tried.contains(&path.join("new/1")), "{tried:?}");
        }
    }

    #[test]
    fn a_mail_folder_no_rule_can_refuse_is_a_fault_of_its_own_name_or_what_it_holds() {
        let faults = |folder: &str| {
            let get = |name: &str| match name {
                "KUREHA_MAIL_DIR" => Some(folder.into()),
                "HOME" => Some("/nowhere/u".into()),
                _ => None,
            };
            fetched_faults(&get, Path::new("/"))
        };
        assert_eq!(faults("/nowhere/u/mail"), []);
        assert_eq!(faults(""), []);
        let named = "/nowhere/mail/送信";
        assert_eq!(faults(named), [Fault::Name(named.into())]);
        // No text of a row could name it again.
        assert_eq!(faults("/nowhere/a\u{7}/../b").len(), 4);
        let home = Fault::TooWide("/nowhere/u".into(), "ホームフォルダ");
        assert_eq!(faults("/nowhere/u"), [home]);
    }

    /// `each_beside` over `paths`, of which each that begins with `/hang` waits until the sender is
    /// dropped, with at most `threads` threads: what was found, how many were left, and what then
    /// comes of the threads left behind.
    fn looked_at(paths: &[&str], threads: usize) -> io::Result<(Vec<PathBuf>, usize)> {
        let (held, wait) = mpsc::channel::<()>();
        let wait = Mutex::new(wait);
        let one = move |path: &Path| {
            if path.to_string_lossy().starts_with("/hang") {
                let _ = wait.lock().unwrap().recv();
            }
            Ok(())
        };
        let (mut found, mut running) = (Vec::new(), Vec::new());
        let mut some = |job: Job| {
            if running.len() == threads {
                return Err(io::Error::other("no more"));
            }
            running.push(std::thread::spawn(job));
            Ok(())
        };
        // Long enough for what does not hang; what does is there to the end of it.
        let until = Instant::now() + std::time::Duration::from_secs(2);
        let paths = paths.iter().map(PathBuf::from).collect();
        let left = each_beside(paths, until, &mut some, one, |path, _| {
            found.push(path.to_path_buf());
        })?;
        // Let go after the deadline, they end, and nothing takes what they find.
        drop(held);
        for thread in running {
            thread.join().unwrap();
        }
        Ok((found, left))
    }

    #[test]
    fn what_waits_in_the_queue_at_the_deadline_is_not_taken() {
        let until = Instant::now() + std::time::Duration::from_secs(1);
        let (mut found, mut running) = (Vec::new(), Vec::new());
        let mut some = |job: Job| {
            running.push(std::thread::spawn(job));
            Ok(())
        };
        let paths = vec!["/a".into(), "/b".into()];
        // The first is slow to be written: the other has been found by then, and waits.
        let left = each_beside(
            paths,
            until,
            &mut some,
            |_| Ok(()),
            |path, _| {
                found.push(path.to_path_buf());
                while Instant::now() < until {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
            },
        );
        assert_eq!((found.len(), left.unwrap()), (1, 1));
        for thread in running {
            thread.join().unwrap();
        }
    }

    #[test]
    fn another_folder_or_record_at_the_same_path_gives_another_code() {
        let dir = Scratch::new("code");
        let (desk, db) = (dir.0.join("desk"), dir.0.join("db"));
        std::fs::create_dir_all(&desk).unwrap();
        std::fs::write(&db, "").unwrap();
        let now = || code(&desk, &desk, &db).unwrap();
        let first = now();
        assert_eq!(first, now());

        // The old one stays beside it, so that its inode is not given again.
        std::fs::rename(&desk, dir.0.join("old desk")).unwrap();
        std::fs::create_dir_all(&desk).unwrap();
        let second = now();
        assert_ne!(first, second);
        std::fs::rename(&db, dir.0.join("old db")).unwrap();
        std::fs::write(&db, "").unwrap();
        assert_ne!(second, now());
    }

    #[test]
    fn a_path_that_hangs_keeps_no_other_from_its_turn_while_a_thread_is_free() {
        let (mut found, left) = looked_at(&["/hang", "/a", "/b"], LOOKERS).unwrap();
        found.sort();
        assert_eq!((found, left), (vec!["/a".into(), "/b".into()], 1));

        let hang: Vec<String> = (0..LOOKERS).map(|n| format!("/hang{n}")).collect();
        let mut paths = vec!["/set"];
        paths.extend(hang.iter().map(String::as_str));
        paths.push("/after");
        let (found, left) = looked_at(&paths, LOOKERS).unwrap();
        assert_eq!((found, left), (vec!["/set".into()], LOOKERS + 1));

        // One thread was all the system gave.
        let (found, left) = looked_at(&["/set", "/hang", "/after"], 1).unwrap();
        assert_eq!((found, left), (vec!["/set".into()], 2));
        let why = looked_at(&["/set"], 0).unwrap_err().to_string();
        assert!(why.contains("スレッド"), "{why}");
    }

    #[test]
    fn nothing_is_written_while_what_no_folder_may_hold_is_not_known() {
        let dir = Scratch::new("kept-hangs");
        let (db, desk) = (dir.0.join("db"), dir.0.join("desk"));
        std::fs::create_dir(&desk).unwrap();
        let (held, wait) = mpsc::channel::<()>();
        let alone = |p: &Path| BTreeSet::from([p.to_path_buf()]);
        let hangs = move || {
            let _ = wait.recv();
            Ok(alone)
        };
        let why = note_in(&db, Some(desk.clone()), hangs).unwrap_err();
        assert!(why.to_string().contains("ホームフォルダなど"), "{why}");
        let rows = || recorded(&store::open(&db).unwrap()).unwrap();
        assert_eq!(rows(), BTreeSet::new());
        drop(held);
        let (code, wrong) = note_in(&db, Some(desk.clone()), move || Ok(alone)).unwrap();
        assert!(code.is_some() && wrong.is_empty(), "{wrong:?}");
        assert_eq!(rows(), BTreeSet::from([desk]));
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
                    let mut other = store::open(&db).unwrap();
                    record(&mut other, &paths(&["/d"]), Timestamp::now()).unwrap();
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
