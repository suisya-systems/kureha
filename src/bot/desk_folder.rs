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
//! the table `desk_folder`, whose rows no start and no setting changes or removes. So are the places
//! where the paths of the table lead by then. A folder that could never be let go of again without harm
//! is refused instead, and not written: one that holds what the model needs or what kureha is made of,
//! and one whose own name the macOS rule could only take as any name (`any_case` in `seatbelt.rs`). The
//! model's command counts at each place it could come to be at, also while it is missing (kureha#342).
//!
//! One thing takes a folder out of the table: the person's own `kureha folders --open <number> --code
//! <code>`, with no bot running (kureha#342; "the way back" below). The code binds it to what the step
//! before showed: the record, every row and where it leads, the folder itself and the names in it. It is
//! no proof that a person typed it: another program that runs as the person can type both steps. It
//! refuses a folder that a setting still names, that a look-up was handed to, or that mounts show
//! elsewhere, and every folder while the service's settings cannot be told.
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
//! - a model command whose place is not known at the start (`KUREHA_MODEL` missing or unreadable, or a
//!   `PATH` changed later): its folder may be written down as the outside program's, and no start has a
//!   model once the command is known, until it is moved out of it or the folder taken out of the record.
//!   The same goes for the token, the temp folder, the DB and the home when their settings are wrong at
//!   a start;
//! - a disk mounted over, or taken away from, a folder above a recorded one when `kureha folders` takes
//!   that one back: the command shows what is at the path then, and a start opens what is there later.
//!   It looks the same as a home or a data folder that is always on a disk of its own;
//! - a file put into a folder between the last look of `kureha folders` and the next start, or written
//!   anew under its old name between the two steps: nobody is shown it;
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
use crate::doctor::OfService;
use crate::{Error, store};

use jiff::Timestamp;
use jiff::tz::TimeZone;
use rusqlite::{Connection, OpenFlags, TransactionBehavior, ffi, params};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::ffi::{OsStr, OsString};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant, SystemTime};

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
                {
                    let more = if *held == COMMAND_PLACE { COMMAND_TODO } else { "" };
                    format!("KUREHA_MAIL_DIR にはメールだけのフォルダを、KUREHA_DESK_DIR には調べもの係だけのフォルダを書いてください。KUREHA_CALENDAR のファイルは、予定だけの専用のフォルダに移し、そのファイルの場所を書いてください{more}")
                },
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

    /// What to do about a folder of the record, which no setting lets go of: `None` for a fault that is
    /// repaired in the same way as one of a folder that is not in it.
    fn todo_recorded(&self) -> Option<&'static str> {
        match self {
            Fault::TooWide(..) => Some(TOO_WIDE_RECORDED_TODO),
            Fault::Within(..) => Some(WITHIN_RECORDED_TODO),
            Fault::Name(_) => Some(NAME_RECORDED_TODO),
            _ => None,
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

impl Found {
    /// What to do, when the folder is one of the record and that makes the repair another one.
    fn todo_recorded(&self) -> Option<&'static str> {
        self.fault.todo_recorded().filter(|_| self.recorded)
    }
}

impl std::fmt::Display for Found {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.todo_recorded() {
            Some(todo) => write!(f, "{}。{todo}", self.fault.told().0),
            None => self.fault.fmt(f),
        }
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

/// The fault `e` carries.
fn found_in(e: &io::Error) -> Option<&Found> {
    e.get_ref().and_then(|e| e.downcast_ref::<Found>())
}

/// The reason the person is told of `e`.
fn why(e: &io::Error) -> Why {
    found_in(e).map_or(Why::Unproven, |found| found.fault.why(found.recorded))
}

/// The model's command, and a place it could be at while it is not there (kureha#342).
const COMMAND: &str = "モデルのコマンド";
const COMMAND_PLACE: &str = "モデルのコマンドが入るはずの場所（PATH のフォルダ）";
const COMMAND_TODO: &str = "。または、KUREHA_MODEL の最初の語を、コマンドのフルパスにしてください";

// What to do about a folder of the record (kureha#342). The DM's words are in `text.rs`.
const TOO_WIDE_RECORDED_TODO: &str = "このフォルダは kureha の記録にあるので、設定を変えても直りません。含まれているものを外へ移すか、パスの途中のリンクやマウントを元に戻すか外してください。間違って記録したフォルダなら、kureha folders で記録から外せます";
const WITHIN_RECORDED_TODO: &str = "このフォルダは kureha の記録にあるので、設定を変えても直りません。パスの途中のリンクやマウントを元に戻すか外してください。間違って記録したフォルダなら、kureha folders で記録から外せます";
const NAME_RECORDED_TODO: &str = "このフォルダは kureha の記録にあるので、設定を変えても直りません。パスの途中のリンクを元に戻すか外してください。間違って記録したフォルダなら、kureha folders で記録から外せます";

const CHANGED: &str = "モデルに読ませないフォルダの記録が、確かめている間に何度も変わりました。ほかに動いている kureha bot を止めてください";

// What the first act of a start says (`note`), in the person's language. None holds the folder's path
// but a fault, which names it as the start's own line does.
const KNOWN: &str = "調べもの係のフォルダは、この kureha の記録にあります（照合番号 {code}）。この行は {at} に起動したプロセス {process} のものです。";
const NOT_NOTED: &str = "調べもの係のフォルダを記録できませんでした：{reason}。kureha doctor の desk folder の行が ok になるまで、そこに鍵を置かないでください。";
const FETCHED_NOT_NOTED: &str = "メールや予定のフォルダ（KUREHA_MAIL_DIR、KUREHA_CALENDAR）の全部または一部を、モデルに読ませないフォルダとして記録できませんでした：{reason}。記録できないうちにこれらの設定を消したり変えたりすると、モデルの子プロセスがそのフォルダの中を読めます。";
const RECORDED_NOT_KEPT: &str = "kureha の記録にあるフォルダを、モデルから守れません：{reason}。";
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
        // Without the setting launchd gives a service the folder a shell has too, systemd none.
        let temp = get("TMPDIR").map(PathBuf::from);
        let temp = temp.unwrap_or_else(|| match cfg!(target_os = "macos") {
            true => std::env::temp_dir(),
            false => "/tmp".into(),
        });
        let commands = config::model_argv_by(get).ok().map(|argv| {
            // A child's own folder in a work root (`WorkRoot`), which a relative path is read from.
            let child = format!("{WORK_ROOT_PREFIX}0-0/0");
            let from = [root, &root.join(&temp).join(child)];
            command_places(&argv[0], &get("PATH").unwrap_or_default(), from)
        });
        let mut named = vec![
            ("ルート（/）", Some(PathBuf::from("/"))),
            ("ホームフォルダ", get("HOME").map(PathBuf::from)),
            ("一時フォルダ", Some(temp)),
            ("kureha のデータベース", store::db_path_by(get).ok()),
            (
                "Discord のトークンファイル",
                config::token_path_by(get).ok(),
            ),
        ];
        let commands = commands.into_iter().flatten();
        named.extend(commands.map(|(what, path)| (what, Some(path))));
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

/// Every place the model's command `name` is or could come to be at, there or not (kureha#342): it may
/// be missing for a moment, as during its update, and a folder written down then would hold it for
/// good. A bare name is looked for in each folder of `path`, up to the first that has it: no child looks
/// further. A relative place counts from where the bot runs and from a child's own folder, the two of
/// `from`, and ends no search, since what is there for one need not be there for the other.
fn command_places(name: &str, path: &OsStr, from: [&Path; 2]) -> Vec<(&'static str, PathBuf)> {
    if name.contains('/') {
        return from.map(|dir| (COMMAND, dir.join(name))).into();
    }
    let mut out = Vec::new();
    for dir in std::env::split_paths(path) {
        let mut runs = false;
        for place in from.map(|from| from.join(&dir).join(name)) {
            let found = crate::doctor::find_executable(&place.to_string_lossy(), OsStr::new(""));
            runs = found.is_some();
            out.push((if runs { COMMAND } else { COMMAND_PLACE }, place));
        }
        if runs && dir.is_absolute() {
            break;
        }
    }
    out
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
    /// Of a folder that is in the record already, and can no longer be refused (kureha#342).
    recorded: Vec<String>,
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
        self.desk.is_empty() && self.fetched.is_empty() && self.recorded.is_empty()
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
    let recorded = wrong.recorded.into_iter();
    let recorded = recorded.map(|why| RECORDED_NOT_KEPT.replace("{reason}", &why));
    let known = known.into_iter().chain(desk).chain(fetched);
    known.chain(recorded).collect()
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
    let rows = recorded(&conn)?;
    let mut paths: Vec<PathBuf> = dir.iter().cloned().collect();
    for path in fetched.iter().chain(&rows).cloned() {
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
        let found = match found {
            Err(e) if rows.contains(path) => {
                let e = of_the_record(e);
                if found_in(&e).is_some_and(|found| found.todo_recorded().is_some()) {
                    return put(&mut wrong.recorded, &e.to_string());
                }
                Err(e)
            }
            found => found,
        };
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

// ---- the way back (kureha#342) ----
//
// `kureha folders` alone takes a folder out of the record, by the person's own hand: no setting, DM,
// message or model is read for it. What it shows first is bound to a code, and the record is changed
// only while all of that still holds.

const LIST_HEAD: &str = "モデルに読ませないフォルダの記録です（記録: {db}）。設定を消しても、モデルのプロセスには読ませません。\n";
const LIST_NONE: &str = "モデルに読ませないフォルダは、記録にありません（記録: {db}）。\n";
const LIST_LINK: &str = "     {path} からも、ここにつながっています\n";
const LIST_NOT_FOLLOWED: &str = "（いまは、つながる先を確かめられません）";
const LIST_HOW: &str = "間違って記録したフォルダを外したいときは、次のように打つと、中身と注意が出ます。それだけでは何も変わりません：\n  kureha folders --open <番号>\n";

const SHOWN_NOT_YET: &str = "まだ何も変えていません（記録: {db}）。\n";
const SHOWN_WHAT: &str = "番号 {n} を記録から外すと、次に kureha を起動したときから、モデルのプロセスがこのフォルダの中を読めるようになります：\n";
const SHOWN_HANDED: &str = "モデルが読んだものはモデル提供元に渡ることがあり、取り消せません。\n";
const SHOWN_ENTRIES: &str =
    "中にあるもの {n} 件のうち、{m} 件です（本人だけが読めるファイルが先）：\n";
const SHOWN_OWN: &str = "（本人だけが読めるファイル。鍵のことがあります）";
const SHOWN_MORE_OWN: &str = "本人だけが読めるファイルは、ほかに {k} 件あります。\n";
const SHOWN_EMPTY: &str = "中には何もありません。\n";
const SHOWN_ABSENT: &str = "いまは、そこに何もありません。あとからできたものも、モデルのプロセスが読めるようになります。\n";
const SHOWN_CARE: &str = "kureha には、どれが鍵かは分かりません。調べもの係の鍵やメールがあるなら、外さないでください。\n鍵があるフォルダを外すときは、先にその鍵を発行元で無効にし、鍵のファイルを消してください。\nこのコマンドは、あなたの権限で動くほかのプログラムや AI エージェントにも打てます。中身は自分で確かめ、次のコマンドは自分で打ってください。\n";
const SHOWN_OUTER: &str = "このフォルダは、記録にある {path} の中にもあります。そちらが記録にあるあいだは、外しても読ませません。\n";
const SHOWN_INNER: &str = "中にある {path} は記録に残るので、引き続き読ませません。\n";
const SHOWN_HOW: &str = "間違って記録したフォルダで、鍵もメールもないことを自分で確かめたら、kureha を止めてから、次のように打ってください：\n  kureha folders --open {n} --code {code}\n";
const SHOWN_AGAIN: &str = "前に見せたときと、フォルダの中身か記録が変わっています。\n";

const OPENED: &str = "番号 {n} を記録から外しました：\n";
const OPENED_READ: &str = "次に kureha を起動したときから、モデルのプロセスがこの中を読めます。ほかに記録にあるフォルダは、引き続き読ませません。\n";
const OPENED_OUTER: &str = "ただし、この中は、記録にある {path} の中にもあるので、まだ読ませません。ほかに記録にあるフォルダも、引き続き読ませません。\n";

const NOT_RUNNING: &str = "kureha bot が動いているので、何も変えていません。kureha を止めてから、もう一度同じように打ってください。";
const NOT_SET: &str = "番号 {n} のフォルダは、いまの設定（{setting}）に書いてあります。先に設定を直してください。何も変えていません。";
const NOT_SERVICE: &str = "kureha のサービスの設定を確かめられないので、番号 {n} を記録から外せません。何も変えていません。{why}。";
const NOT_HANDED: &str = "番号 {n} は、調べものを渡したことがある調べもの係のフォルダです。鍵があるかもしれないので、記録から外せません。何も変えていません。";
const NOT_MOUNTED: &str = "番号 {n} のフォルダは、マウントで別の場所からも見えているか、中に別のものがマウントされています。何が読めるようになるかを確かめられないので、記録から外せません。何も変えていません。先にマウントを外してください。";
const NOT_NEWER: &str =
    "この記録は新しい kureha のものなので、読めません（{db}）。何も変えていません。";
const NOT_LISTED: &str = "番号 {n} のフォルダの中を確かめられないので、記録から外せません（{error}）。何も変えていません。";
const NOT_THERE: &str = "番号 {n} のフォルダは記録にありません。何も変えていません。番号は kureha folders で確かめてください。";
const NO_RECORD: &str = "kureha の記録がありません（{db}）。何も変えていません。";
const NOT_IN_TIME: &str = "時間内に終わりませんでした";

/// How long the look into a folder may take: it may be a large one.
const LISTING: Duration = Duration::from_secs(60);
/// The most names of a folder's contents that are shown.
const SHOWN_MOST: usize = 50;

/// Why nothing was done.
#[derive(Debug)]
enum NotDone {
    /// In whole sentences for the person.
    Refused(String),
    /// The folder or the record is not as it was shown: what is shown now, with the code for it.
    Again(String),
    Failed(Error),
}

impl<E: Into<Error>> From<E> for NotDone {
    fn from(e: E) -> NotDone {
        NotDone::Failed(e.into())
    }
}

/// Runs `kureha folders <args>`; `None` for arguments it does not know.
pub fn folders(args: &[String]) -> Option<ExitCode> {
    let done = match args {
        [] => list_words(),
        [flag, number] if flag == "--open" => open(number, None),
        [flag, number, with, code] if flag == "--open" && with == "--code" => {
            open(number, Some(code))
        }
        _ => return None,
    };
    let print = |text: &str| io::Write::write_all(&mut io::stdout().lock(), text.as_bytes());
    Some(match done {
        Ok(text) if print(&text).is_ok() => ExitCode::SUCCESS,
        Ok(_) => ExitCode::FAILURE,
        Err(NotDone::Again(text)) => {
            let _ = print(&text);
            ExitCode::FAILURE
        }
        Err(NotDone::Refused(text)) => {
            eprintln!("{text}");
            ExitCode::FAILURE
        }
        Err(NotDone::Failed(e)) => {
            eprintln!("kureha: {e}");
            ExitCode::FAILURE
        }
    })
}

/// `s` with a mark in the place of each character that a terminal obeys or does not show.
fn plain(s: &str) -> String {
    use super::layout;
    const MARK: char = '\u{fffd}';
    let marked = |c: char| if c.is_control() { MARK } else { c };
    let mut s: String = s.chars().map(marked).collect();
    // Without one of them, another may no longer be part of a sign that is drawn.
    loop {
        let hidden: BTreeSet<usize> = layout::hidden_in(&s, layout::Place::Line)
            .into_iter()
            .filter(|(_, c)| *c != MARK)
            .map(|(at, _)| at)
            .collect();
        if hidden.is_empty() {
            return s;
        }
        let drawn = |(at, c)| if hidden.contains(&at) { MARK } else { c };
        s = s.char_indices().map(drawn).collect();
    }
}

fn plain_path(path: &Path) -> String {
    plain(&path.to_string_lossy())
}

/// The record the command is about: the one the shell names with `KUREHA_DB`, else the service's, else
/// the shell's own. With no record there the error says so.
fn record_path(service: &OfService) -> Result<PathBuf, NotDone> {
    let db = match (var("KUREHA_DB"), service) {
        (None, OfService::Told(gets)) => gets
            .root
            .join(store::db_path_by(&|name: &str| gets.get(name))?),
        _ => store::db_path()?,
    };
    crate::service::plain_file(&db)?;
    match db.is_file() {
        true => Ok(db.canonicalize()?),
        false => Err(NotDone::Refused(
            NO_RECORD.replace("{db}", &plain_path(&db)),
        )),
    }
}

/// Which file or folder stands at a path: its device and its number there.
type Is = (u64, u64);

fn is_at(path: &Path) -> io::Result<Is> {
    std::fs::symlink_metadata(path).map(|m| (m.dev(), m.ino()))
}

/// Where a path leads, by every link on the way.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Led {
    path: PathBuf,
    /// `None` when nothing is there.
    is: Option<Is>,
}

/// Follows each of `paths`, in 10 seconds for all. The error says why one could not be followed.
fn led(paths: BTreeSet<PathBuf>) -> Result<BTreeMap<PathBuf, Result<Led, String>>, Error> {
    let one = |path: &Path| {
        let path = walk(path)?.path;
        match is_at(&path) {
            Ok(is) => Ok(Led { path, is: Some(is) }),
            Err(e) if absent(&e) => Ok(Led { path, is: None }),
            Err(e) => Err(e),
        }
    };
    let late = || Err(NOT_FOLLOWED.replace("{n}", "1"));
    let mut out: BTreeMap<_, _> = paths.iter().map(|p| (p.clone(), late())).collect();
    let until = Instant::now() + PREPARE_DEADLINE;
    let paths = paths.into_iter().collect();
    each_beside(paths, until, &mut spawn, one, |path, found| {
        out.insert(path.to_path_buf(), found.map_err(|e| e.to_string()));
    })?;
    Ok(out)
}

/// One row of the table.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Row {
    id: i64,
    path: PathBuf,
    at: String,
    /// `None` when it cannot be told where the path leads.
    led: Option<Led>,
}

/// The record at one moment, read and not changed.
#[derive(Debug)]
struct Record {
    db: PathBuf,
    is: Is,
    rows: Vec<Row>,
    /// Why the rows with no `led` have none, by their path.
    lost: BTreeMap<PathBuf, String>,
    /// The folder of every look-up that was handed over or may have been, as it was written then, and
    /// where that path leads now.
    handed: BTreeSet<PathBuf>,
}

/// The rows that lead to one folder, under the lowest of their numbers.
#[derive(Debug)]
struct Numbered<'a> {
    number: i64,
    rows: Vec<&'a Row>,
}

impl Numbered<'_> {
    fn led(&self) -> Option<&Led> {
        self.rows.first().and_then(|row| row.led.as_ref())
    }

    /// The folder itself, or the path as it is written where that cannot be told.
    fn folder(&self) -> &Path {
        self.led().map_or(&self.rows[0].path, |led| &led.path)
    }

    /// The other paths of the record that lead there.
    fn links(&self) -> impl Iterator<Item = &Path> {
        let paths = self.rows.iter().map(|row| row.path.as_path());
        paths.filter(|path| *path != self.folder())
    }

    fn paths(&self) -> String {
        let all = std::iter::once(self.folder()).chain(self.links());
        all.map(|path| format!("  {}\n", plain_path(path)))
            .collect()
    }
}

impl Record {
    /// Reads the record with a connection that makes, migrates and changes nothing.
    fn look(db: &Path) -> Result<Record, NotDone> {
        let conn = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        Record::read(&conn, db)
    }

    fn read(conn: &Connection, db: &Path) -> Result<Record, NotDone> {
        let refused = |words: &str| NotDone::Refused(words.replace("{db}", &plain_path(db)));
        let version: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
        if version == 0 {
            return Err(refused(NO_RECORD));
        }
        if version > store::SCHEMA_VERSION {
            return Err(refused(NOT_NEWER));
        }
        // A record of an older form may not have the table yet.
        let has = |table: &str| -> Result<bool, Error> {
            let there =
                "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)";
            Ok(conn.query_row(there, [table], |r| r.get(0))?)
        };
        let mut rows: Vec<Row> = Vec::new();
        if has("desk_folder")? {
            let mut all = conn
                .prepare("SELECT id, path, at FROM desk_folder WHERE account = ?1 ORDER BY id")?;
            let all = all.query_map([ACCOUNT], |r| {
                Ok(Row {
                    id: r.get(0)?,
                    path: PathBuf::from(r.get::<_, String>(1)?),
                    at: r.get(2)?,
                    led: None,
                })
            })?;
            rows = all.collect::<Result<_, _>>()?;
        }
        let mut handed: BTreeSet<PathBuf> = BTreeSet::new();
        if has("job")? {
            let mut all = conn.prepare("SELECT folder FROM job WHERE called_at IS NOT NULL")?;
            let all = all.query_map([], |r| r.get::<_, String>(0))?;
            handed = all
                .map(|r| r.map(PathBuf::from))
                .collect::<Result<_, _>>()?;
        }
        let paths = rows.iter().map(|row| &row.path).chain(&handed);
        let led = led(paths.cloned().collect())?;
        for path in handed.clone() {
            handed.extend(led[&path].as_ref().ok().map(|led| led.path.clone()));
        }
        let mut lost = BTreeMap::new();
        for row in &mut rows {
            // Two rows can have one path, as `/a/desk` and `/a/desk/`.
            match &led[&row.path] {
                Ok(led) => row.led = Some(led.clone()),
                Err(why) => drop(lost.insert(row.path.clone(), why.clone())),
            }
        }
        Ok(Record {
            db: db.to_path_buf(),
            is: is_at(db)?,
            rows,
            lost,
            handed,
        })
    }

    /// Whether it is the same file with the same rows, which lead to the same places.
    fn same(&self, other: &Record) -> bool {
        (&self.db, self.is, &self.rows) == (&other.db, other.is, &other.rows)
    }

    fn numbered(&self) -> Vec<Numbered<'_>> {
        let mut out: Vec<Numbered> = Vec::new();
        for row in &self.rows {
            let led = row.led.as_ref().map(|led| &led.path);
            let same = |of: &&mut Numbered| led.is_some() && of.led().map(|l| &l.path) == led;
            match out.iter_mut().find(same) {
                Some(of) => of.rows.push(row),
                None => out.push(Numbered {
                    number: row.id,
                    rows: vec![row],
                }),
            }
        }
        out
    }

    /// The other recorded folders that `folder` lies in, and those that lie in it.
    fn around_and_in(&self, folder: &Path) -> (Vec<PathBuf>, Vec<PathBuf>) {
        let all = self.numbered();
        let others = all.iter().map(Numbered::folder).filter(|o| *o != folder);
        let others: Vec<&Path> = others.collect();
        let of = |want: &dyn Fn(&Path) -> bool| {
            let found = others.iter().filter(|other| want(other));
            found.map(|other| other.to_path_buf()).collect()
        };
        (
            of(&|other| folder.starts_with(other)),
            of(&|other| other.starts_with(folder)),
        )
    }

    /// Refuses a folder that a setting still names, whose look-ups were handed over, or that mounts
    /// show elsewhere, and any while the service's settings are not known.
    fn may_go(&self, of: &Numbered, service: &OfService) -> Result<(), NotDone> {
        let n = of.number.to_string();
        let refused = |words: &str| NotDone::Refused(words.replace("{n}", &n));
        let not_told = |why: &str| NotDone::Refused(not_listed(&n, why));
        let Some(led) = of.led() else {
            let why = self.lost.get(&of.rows[0].path);
            return Err(not_told(why.map_or(NOT_IN_TIME, String::as_str)));
        };
        if let OfService::Untold(why) = service {
            let why = plain(why.trim_end_matches('。'));
            return Err(refused(&NOT_SERVICE.replace("{why}", &why)));
        }
        if let Some(setting) = named_by(of, led, service, &not_told)? {
            return Err(refused(&NOT_SET.replace("{setting}", &setting)));
        }
        let mut paths = of.rows.iter().map(|row| &row.path).chain([&led.path]);
        let near = |path: &PathBuf| {
            let met = |job: &PathBuf| job.starts_with(path) || path.starts_with(job);
            self.handed.iter().any(met)
        };
        if paths.any(near) {
            return Err(refused(NOT_HANDED));
        }
        // Another disk mounted on the folder hides what is in it.
        let own_disk = match led.is {
            Some((disk, _)) => disk_around(&led.path).is_ok_and(|around| around == disk),
            None => true,
        };
        match own_disk && no_mount_in(&led.path).unwrap_or(false) {
            true => Ok(()),
            false => Err(refused(NOT_MOUNTED)),
        }
    }
}

/// The disk that the folder around `folder` is on.
fn disk_around(folder: &Path) -> io::Result<u64> {
    let around = folder.parent().unwrap_or(folder);
    std::fs::metadata(around).map(|m| m.dev())
}

fn not_listed(number: &str, why: &str) -> String {
    let words = NOT_LISTED.replace("{n}", number);
    words.replace("{error}", &plain(why))
}

/// Whether the system's table of mounts has none with a part in `folder`. Linux alone can show a folder
/// at two places; elsewhere a mount is another disk, which is looked for apart.
fn no_mount_in(folder: &Path) -> io::Result<bool> {
    #[cfg(target_os = "linux")]
    return super::isolate::no_mount_in(folder);
    #[cfg(not(target_os = "linux"))]
    Ok(!folder.as_os_str().is_empty())
}

/// The setting of this shell or of the service that names one of the paths of `of` or leads to its
/// folder. One that cannot be followed may lead there: that is refused with `not_told`.
fn named_by(
    of: &Numbered,
    to: &Led,
    service: &OfService,
    not_told: &dyn Fn(&str) -> NotDone,
) -> Result<Option<String>, NotDone> {
    let mut named = folders_set(&var, &std::env::current_dir()?);
    if let OfService::Told(gets) = service {
        let of_service = folders_set(&|name: &str| gets.get(name), &gets.root);
        let worded = of_service.into_iter();
        named.extend(worded.map(|(name, path)| (format!("サービスの {name}"), path)));
    }
    let all = led(named.iter().map(|(_, path)| path.clone()).collect())?;
    for (name, path) in named {
        let leads = match &all[&path] {
            Ok(led) => led.path == to.path,
            Err(why) => return Err(not_told(&format!("{name}：{why}"))),
        };
        if leads || of.rows.iter().any(|row| row.path == path) {
            return Ok(Some(name));
        }
    }
    Ok(None)
}

/// The folders a start with these settings writes down, each with the setting that names it.
fn folders_set(get: &dyn Fn(&str) -> Option<OsString>, root: &Path) -> Vec<(String, PathBuf)> {
    let desk = config::desk(get).ok().and_then(|desk| desk.dir);
    let mail = config::mail_into(get, root);
    let fetched = config::fetched_into(get, root).into_iter().map(|path| {
        let setting = match mail.contains(&path) {
            true => super::mail::SETTING,
            false => super::calendar::SETTING,
        };
        (setting.to_string(), path)
    });
    let desk = desk.map(|path| ("KUREHA_DESK_DIR".to_string(), path));
    desk.into_iter().chain(fetched).collect()
}

/// What tells a folder from another one made later at its path, which may get the same number: when it
/// was made, or where the system does not say, when it last changed.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Born {
    Made(SystemTime),
    Changed(i64, i64),
}

fn born(folder: &Path) -> io::Result<Option<Born>> {
    match std::fs::symlink_metadata(folder) {
        Ok(m) => Ok(Some(match m.created() {
            Ok(made) => Born::Made(made),
            Err(_) => Born::Changed(m.ctime(), m.ctime_nsec()),
        })),
        Err(e) if absent(&e) => Ok(None),
        Err(e) => Err(e),
    }
}

/// One thing in a folder, at any depth: where, and what kind with which rights.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
struct Entry {
    path: PathBuf,
    mode: u32,
    /// Of a folder, the disk it is on.
    disk: Option<u64>,
}

impl Entry {
    /// Whether it is a file that nobody but its owner may read by its own rights, as a key is.
    fn own(&self) -> bool {
        const KIND: u32 = 0o170_000;
        const FILE: u32 = 0o100_000;
        const OTHERS_READ: u32 = 0o044;
        self.mode & KIND == FILE && self.mode & OTHERS_READ == 0
    }
}

/// Whether a folder of `entries` is on another disk than `disk`: something is mounted on it, which hides
/// what is in it.
fn another_disk(disk: Option<u64>, entries: &[Entry]) -> bool {
    let mut disks = entries.iter().filter_map(|entry| entry.disk);
    disks.any(|other| Some(other) != disk)
}

/// All that is in `folder`, in order. No link is followed. An error when not all of it can be listed.
fn contents(folder: &Path) -> Result<Vec<Entry>, String> {
    let list = |folder: &Path| {
        let mut entries = Vec::new();
        let one = Names {
            folders: BTreeSet::from([folder.to_path_buf()]),
            known: BTreeSet::new(),
        };
        one.each(|path, m| {
            // Of something else than a folder, that itself.
            if path != folder || !m.is_dir() {
                let path = match path.strip_prefix(folder) {
                    Ok(inside) if path != folder => inside,
                    _ => path,
                };
                entries.push(Entry {
                    path: path.to_path_buf(),
                    mode: m.mode(),
                    disk: m.is_dir().then(|| m.dev()),
                });
            }
            Ok(true)
        })?;
        entries.sort();
        Ok(entries)
    };
    let mut out = Err(NOT_IN_TIME.to_string());
    let until = Instant::now() + LISTING;
    let paths = vec![folder.to_path_buf()];
    each_beside(paths, until, &mut spawn, list, |_, found| {
        out = found.map_err(|e| match found_in(&e).map(|found| &found.fault) {
            Some(Fault::Unlisted(path, why)) => format!("{}：{why}", path.display()),
            _ => e.to_string(),
        });
    })
    .map_err(|e| e.to_string())?;
    out
}

/// A folder as the first step shows it: all that its code is made of.
#[derive(Debug)]
struct Shown {
    number: i64,
    record: Record,
    born: Option<Born>,
    entries: Vec<Entry>,
}

impl Shown {
    fn look(db: &Path, number: &str, service: &OfService) -> Result<Shown, NotDone> {
        let record = Record::look(db)?;
        let all = record.numbered();
        let of = all.iter().find(|of| of.number.to_string() == number);
        let Some(of) = of else {
            let words = NOT_THERE.replace("{n}", &plain(number));
            return Err(NotDone::Refused(words));
        };
        record.may_go(of, service)?;
        let not_told = |why: String| NotDone::Refused(not_listed(number, &why));
        let folder = of.folder();
        // Before the look inside: a folder put in its place meanwhile is another one.
        let born = born(folder).map_err(|e| not_told(e.to_string()))?;
        let entries = contents(folder).map_err(not_told)?;
        let disk = of.led().and_then(|led| led.is).map(|(disk, _)| disk);
        if another_disk(disk, &entries) {
            return Err(NotDone::Refused(NOT_MOUNTED.replace("{n}", number)));
        }
        Ok(Shown {
            number: of.number,
            born,
            entries,
            record,
        })
    }

    fn of(&self) -> Option<Numbered<'_>> {
        let mut all = self.record.numbered().into_iter();
        all.find(|of| of.number == self.number)
    }

    /// The same for the same folder with the same things in it, in the same record with the same rows,
    /// within one build of kureha. A guard against a change nobody saw, not a secret.
    fn code(&self) -> String {
        let Record { db, is, rows, .. } = &self.record;
        let mut hasher = DefaultHasher::new();
        (db, is, rows, self.number).hash(&mut hasher);
        (&self.born, &self.entries).hash(&mut hasher);
        format!("{:016x}", hasher.finish())
    }

    fn words(&self) -> String {
        let Some(of) = self.of() else {
            return String::new();
        };
        let n = self.number.to_string();
        let mut out = SHOWN_NOT_YET.replace("{db}", &plain_path(&self.record.db));
        out.push_str(&SHOWN_WHAT.replace("{n}", &n));
        out.push_str(&of.paths());
        out.push_str(SHOWN_HANDED);
        out.push_str(&self.entries_words());
        out.push_str(SHOWN_CARE);
        let (around, inside) = self.record.around_and_in(of.folder());
        for (words, folders) in [(SHOWN_OUTER, around), (SHOWN_INNER, inside)] {
            for folder in folders {
                out.push_str(&words.replace("{path}", &plain_path(&folder)));
            }
        }
        let how = SHOWN_HOW.replace("{n}", &n);
        out.push_str(&how.replace("{code}", &self.code()));
        out
    }

    fn entries_words(&self) -> String {
        if self.born.is_none() {
            return SHOWN_ABSENT.into();
        }
        if self.entries.is_empty() {
            return SHOWN_EMPTY.into();
        }
        let (own, others): (Vec<_>, Vec<_>) = self.entries.iter().partition(|e| e.own());
        let more_own = own.len().saturating_sub(SHOWN_MOST);
        let all = own.into_iter().chain(others);
        let shown: Vec<&Entry> = all.take(SHOWN_MOST).collect();
        let head = SHOWN_ENTRIES.replace("{n}", &self.entries.len().to_string());
        let mut out = head.replace("{m}", &shown.len().to_string());
        for entry in shown {
            let mark = if entry.own() { SHOWN_OWN } else { "" };
            out.push_str(&format!("  {}{mark}\n", plain_path(&entry.path)));
        }
        if more_own > 0 {
            out.push_str(&SHOWN_MORE_OWN.replace("{k}", &more_own.to_string()));
        }
        out
    }

    fn opened_words(&self) -> String {
        let Some(of) = self.of() else {
            return String::new();
        };
        let head = OPENED.replace("{n}", &self.number.to_string());
        let (around, _) = self.record.around_and_in(of.folder());
        let last = match around.first() {
            Some(outer) => OPENED_OUTER.replace("{path}", &plain_path(outer)),
            None => OPENED_READ.to_string(),
        };
        format!("{head}{}{last}", of.paths())
    }

    /// Takes the folder out of the record that `conn` has open, and says whether it did. Nothing is
    /// changed when anything is not as it was shown, or when it may no longer go by the settings as
    /// `service` gives them now.
    fn take_back(
        &self,
        conn: &mut Connection,
        service: impl Fn() -> OfService,
    ) -> Result<bool, NotDone> {
        self.take_back_by(conn, contents, service)
    }

    /// [`Shown::take_back`], with what `list` gives as what is in the folder now.
    fn take_back_by(
        &self,
        conn: &mut Connection,
        list: impl Fn(&Path) -> Result<Vec<Entry>, String>,
        service: impl Fn() -> OfService,
    ) -> Result<bool, NotDone> {
        let Some(of) = self.of() else {
            return Ok(false);
        };
        let db = &self.record.db;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        // The file at the path is the one that was shown, and it is the one this connection has open.
        let same_file = || -> Result<bool, Error> {
            Ok(is_at(db).is_ok_and(|is| is == self.record.is) && !has_moved(&tx)?)
        };
        if !same_file()? {
            return Ok(false);
        }
        // First, since it may take a minute: all that is asked below is asked after it.
        if list(of.folder()).ok().as_ref() != Some(&self.entries) {
            return Ok(false);
        }
        let now = Record::read(&tx, db)?;
        if !now.same(&self.record) {
            return Ok(false);
        }
        let service = service();
        if record_path(&service)? != *db {
            return Ok(false);
        }
        now.may_go(&of, &service)?;
        // Meanwhile a link can have turned or the folder been replaced. What is left is the moment from
        // each of these looks to the commit, and the same after it until the next start: no look closes
        // that.
        if !Record::read(&tx, db)?.same(&self.record) || born(of.folder())? != self.born {
            return Ok(false);
        }
        for row in &of.rows {
            tx.execute("DELETE FROM desk_folder WHERE id = ?1", [row.id])?;
        }
        let (number, count) = (self.number.to_string(), of.rows.len());
        let detail = format!("paths={count}");
        let kind = store::kind::FOLDER_OPENED;
        store::append(&tx, Timestamp::now(), kind, &number, &detail)?;
        if !same_file()? {
            return Ok(false);
        }
        tx.commit()?;
        Ok(true)
    }
}

/// Whether the file `conn` has open is no longer the one at its path: another was put there, before
/// the open or after it.
fn has_moved(conn: &Connection) -> Result<bool, Error> {
    let mut moved: std::ffi::c_int = 0;
    // SAFETY: the connection is open while it is borrowed, the name ends with a NUL, and SQLite writes
    // one int to the place this operation is given.
    let code = unsafe {
        ffi::sqlite3_file_control(
            conn.handle(),
            c"main".as_ptr(),
            ffi::SQLITE_FCNTL_HAS_MOVED,
            std::ptr::from_mut(&mut moved).cast(),
        )
    };
    match code {
        ffi::SQLITE_OK => Ok(moved != 0),
        code => Err(rusqlite::Error::SqliteFailure(ffi::Error::new(code), None).into()),
    }
}

/// `kureha folders`.
fn list_words() -> Result<String, NotDone> {
    let record = Record::look(&record_path(&crate::doctor::of_service())?)?;
    let db = plain_path(&record.db);
    let all = record.numbered();
    if all.is_empty() {
        return Ok(LIST_NONE.replace("{db}", &db));
    }
    let mut out = LIST_HEAD.replace("{db}", &db);
    for of in all {
        let lost = of.led().map_or(LIST_NOT_FOLLOWED, |_| "");
        let folder = plain_path(of.folder());
        out.push_str(&format!("{:>3}  {folder}{lost}\n", of.number));
        for link in of.links() {
            out.push_str(&LIST_LINK.replace("{path}", &plain_path(link)));
        }
    }
    out.push_str(LIST_HOW);
    Ok(out)
}

/// `kureha folders --open <number>`, with `--code <code>` when the person gives one.
fn open(number: &str, code: Option<&str>) -> Result<String, NotDone> {
    let service = crate::doctor::of_service();
    let db = record_path(&service)?;
    // Held until the command ends, so that no start writes or follows a row meanwhile.
    if code.is_some() && !crate::service::take_record(&db)? {
        return Err(NotDone::Refused(NOT_RUNNING.into()));
    }
    let shown = Shown::look(&db, number, &service)?;
    let Some(code) = code else {
        return Ok(shown.words());
    };
    let again = |shown: Shown| NotDone::Again(format!("{SHOWN_AGAIN}{}", shown.words()));
    if code != shown.code() {
        return Err(again(shown));
    }
    // It makes no file and brings the record to no newer form.
    let mut conn = Connection::open_with_flags(&db, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    match shown.take_back(&mut conn, crate::doctor::of_service)? {
        true => Ok(shown.opened_words()),
        // By the settings as they are now, which may choose another record.
        false => {
            let service = crate::doctor::of_service();
            let db = record_path(&service)?;
            Err(again(Shown::look(&db, number, &service)?))
        }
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
    fn a_relative_place_of_the_command_counts_from_a_childs_own_folder_too() {
        let dir = Scratch::new("command-child");
        let desk = dir.0.join("temp/desk");
        std::fs::create_dir_all(&desk).unwrap();
        for (command, path, what) in [
            ("model", "../../desk", COMMAND_PLACE),
            ("model", ":../../desk:/nowhere", COMMAND_PLACE),
            ("../../desk/model", "/nowhere", COMMAND),
        ] {
            let get = |name: &str| match name {
                "KUREHA_MODEL" => Some(format!("[\"{command}\"]").into()),
                "PATH" => Some(path.into()),
                "TMPDIR" => Some(dir.0.join("temp").into()),
                _ => None,
            };
            let kept = Kept::found(&get, Path::new("/"));
            let fault = kept.not_in(&desk).unwrap_err();
            assert_eq!(fault, Fault::TooWide(desk.clone(), what), "{path}");
            assert_eq!(kept.not_in(&dir.0.join("temp/other")), Ok(()));
        }
    }

    /// A record with one folder, which the service uses.
    struct Mistake {
        dir: Scratch,
        db: PathBuf,
        folder: PathBuf,
    }

    impl Mistake {
        fn new(name: &str) -> Mistake {
            let dir = Scratch::new(name);
            let (db, folder) = (dir.0.join("db"), dir.0.join("folder"));
            std::fs::create_dir(&folder).unwrap();
            let mut conn = store::open(&db).unwrap();
            let folders = BTreeSet::from([folder.clone()]);
            record(&mut conn, &folders, Timestamp::now()).unwrap();
            Mistake { dir, db, folder }
        }

        fn service(&self, more: &[(&str, &Path)]) -> OfService {
            let vars = [&[("KUREHA_DB", self.db.as_path())], more].concat();
            OfService::Told(crate::doctor::Gets::of(&vars))
        }

        fn shown(&self) -> Shown {
            Shown::look(&self.db, "1", &self.service(&[])).unwrap()
        }

        fn open(&self) -> Connection {
            Connection::open_with_flags(&self.db, OpenFlags::SQLITE_OPEN_READ_WRITE).unwrap()
        }
    }

    #[test]
    fn a_record_put_in_the_others_place_is_not_written() {
        for back in [false, true] {
            let case = Mistake::new(&format!("swap-{back}"));
            let shown = case.shown();
            let first = case.dir.0.join("first");
            std::fs::rename(&case.db, &first).unwrap();
            std::fs::copy(&first, &case.db).unwrap();
            let before = std::fs::read(&case.db).unwrap();
            let mut conn = case.open();
            // SQLite opens the file at the first read.
            recorded(&conn).unwrap();
            let mut copy = case.db.clone();
            if back {
                copy = case.dir.0.join("copy");
                std::fs::rename(&case.db, &copy).unwrap();
                std::fs::rename(&first, &case.db).unwrap();
            }
            let done = shown.take_back(&mut conn, || case.service(&[]));
            assert!(matches!(done, Ok(false)), "{back}: {done:?}");
            drop(conn);
            assert!(std::fs::read(copy).unwrap() == before, "{back}");
            assert_eq!(recorded(&case.open()).unwrap().len(), 1);
        }
        let case = Mistake::new("swap-none");
        let done = case
            .shown()
            .take_back(&mut case.open(), || case.service(&[]));
        assert!(matches!(done, Ok(true)), "{done:?}");
        assert_eq!(recorded(&case.open()).unwrap(), BTreeSet::new());
    }

    #[test]
    fn a_file_that_came_after_the_look_inside_keeps_the_folder() {
        let case = Mistake::new("late-file");
        let shown = case.shown();
        std::fs::write(case.folder.join("key"), "x").unwrap();
        let done = shown.take_back(&mut case.open(), || case.service(&[]));
        assert!(matches!(done, Ok(false)), "{done:?}");
        assert_eq!(recorded(&case.open()).unwrap().len(), 1);
    }

    /// The folder is not taken back when `change` is made while the settings are read, after the first
    /// comparison.
    #[track_caller]
    fn stays_after(case: &Mistake, change: impl Fn()) {
        let rows = recorded(&case.open()).unwrap();
        let done = case.shown().take_back(&mut case.open(), || {
            change();
            case.service(&[])
        });
        assert!(matches!(done, Ok(false)), "{done:?}");
        assert_eq!(recorded(&case.open()).unwrap(), rows);
    }

    #[test]
    fn a_link_turned_while_the_settings_are_read_keeps_the_folder() {
        use std::os::unix::fs::symlink;
        let case = Mistake::new("late-link");
        let (link, other) = (case.dir.0.join("link"), case.dir.0.join("other"));
        std::fs::create_dir(&other).unwrap();
        symlink(&case.folder, &link).unwrap();
        let links = BTreeSet::from([link.clone()]);
        record(&mut case.open(), &links, Timestamp::now()).unwrap();
        stays_after(&case, || {
            std::fs::remove_file(&link).unwrap();
            symlink(&other, &link).unwrap();
        });
    }

    #[test]
    fn an_empty_folder_replaced_while_the_settings_are_read_stays() {
        let case = Mistake::new("late-folder");
        stays_after(&case, || {
            // The first one stays, so that its number is not given again.
            std::fs::rename(&case.folder, case.dir.0.join("old")).unwrap();
            std::fs::create_dir(&case.folder).unwrap();
        });
    }

    #[test]
    fn what_changes_during_the_last_listing_keeps_the_folder() {
        use std::cell::Cell;
        use std::os::unix::fs::symlink;
        // A setting that begins to name the folder.
        let case = Mistake::new("listing-setting");
        let named = Cell::new(false);
        let list = |folder: &Path| {
            named.set(true);
            contents(folder)
        };
        let service = || match named.get() {
            true => case.service(&[("KUREHA_DESK_DIR", &case.folder)]),
            false => case.service(&[]),
        };
        let done = case.shown().take_back_by(&mut case.open(), list, service);
        assert!(matches!(done, Err(NotDone::Refused(_))), "{done:?}");
        assert_eq!(recorded(&case.open()).unwrap().len(), 1);

        // A link that turns, and a folder that is replaced, once it was listed.
        let case = Mistake::new("listing-link");
        let (link, old) = (case.dir.0.join("link"), case.dir.0.join("old"));
        symlink(&case.folder, &link).unwrap();
        let links = BTreeSet::from([link.clone()]);
        record(&mut case.open(), &links, Timestamp::now()).unwrap();
        let turned = |folder: &Path| {
            let found = contents(folder);
            std::fs::remove_file(&link).unwrap();
            symlink(&case.dir.0, &link).unwrap();
            found
        };
        let replaced = |folder: &Path| {
            let found = contents(folder);
            std::fs::rename(folder, &old).unwrap();
            std::fs::create_dir(folder).unwrap();
            found
        };
        let service = || case.service(&[]);
        let done = case.shown().take_back_by(&mut case.open(), turned, service);
        assert!(matches!(done, Ok(false)), "{done:?}");
        let done = case
            .shown()
            .take_back_by(&mut case.open(), replaced, service);
        assert!(matches!(done, Ok(false)), "{done:?}");
        assert_eq!(recorded(&case.open()).unwrap().len(), 2);
    }

    #[test]
    fn a_setting_written_after_the_look_inside_keeps_the_folder() {
        let case = Mistake::new("late-setting");
        let shown = case.shown();
        let late = || case.service(&[("KUREHA_DESK_DIR", &case.folder)]);
        let done = shown.take_back(&mut case.open(), late);
        let named = |words: &str| words.contains("サービスの KUREHA_DESK_DIR");
        assert!(
            matches!(&done, Err(NotDone::Refused(words)) if named(words)),
            "{done:?}"
        );
        let done = shown.take_back(&mut case.open(), || OfService::Untold("x".into()));
        assert!(done.is_err() || matches!(done, Ok(false)), "{done:?}");
        // The service uses another record by now.
        let other = case.dir.0.join("other");
        drop(store::open(&other).unwrap());
        let moved = || OfService::Told(crate::doctor::Gets::of(&[("KUREHA_DB", &other)]));
        let done = shown.take_back(&mut case.open(), moved);
        assert!(matches!(done, Ok(false)), "{done:?}");
        assert_eq!(recorded(&case.open()).unwrap().len(), 1);
    }

    #[test]
    fn a_folder_made_again_with_the_same_number_gives_another_code() {
        let case = Mistake::new("made-again");
        let mut shown = case.shown();
        let code = shown.code();
        assert_eq!(case.shown().code(), code);
        let made = SystemTime::UNIX_EPOCH;
        for other in [None, Some(Born::Made(made)), Some(Born::Changed(1, 2))] {
            shown.born = other;
            assert_ne!(shown.code(), code);
        }
    }

    #[test]
    fn a_folder_with_another_disk_on_it_or_in_it_stays() {
        let case = Mistake::new("disks");
        let record = Record::look(&case.db).unwrap();
        let service = case.service(&[]);
        assert!(record.may_go(&record.numbered()[0], &service).is_ok());
        // As `stat` tells of a folder that something is mounted on.
        let mut mounted = Record::look(&case.db).unwrap();
        let is = &mut mounted.rows[0].led.as_mut().unwrap().is;
        *is = is.map(|(disk, n)| (disk + 1, n));
        let done = mounted.may_go(&mounted.numbered()[0], &service);
        let told = |words: &str| words.contains("マウント");
        assert!(matches!(&done, Err(NotDone::Refused(words)) if told(words)));

        let entry = |disk| Entry {
            path: "in".into(),
            mode: 0,
            disk,
        };
        assert!(!another_disk(Some(1), &[entry(None), entry(Some(1))]));
        assert!(another_disk(Some(1), &[entry(Some(1)), entry(Some(2))]));
    }

    #[test]
    fn two_spellings_of_one_path_are_one_number_and_go_together() {
        let case = Mistake::new("spellings");
        let add = "INSERT INTO desk_folder (account, path, at) VALUES (1, ?1, 'x')";
        let slash = format!("{}/", case.folder.display());
        case.open().execute(add, [slash]).unwrap();
        let shown = case.shown();
        assert_eq!(shown.of().unwrap().rows.len(), 2);
        let done = shown.take_back(&mut case.open(), || case.service(&[]));
        assert!(matches!(done, Ok(true)), "{done:?}");
        assert_eq!(recorded(&case.open()).unwrap(), BTreeSet::new());
    }

    #[test]
    fn nothing_a_terminal_obeys_is_shown() {
        let shown = "a\u{fffd}[31m\u{fffd}b\u{fffd}c";
        assert_eq!(plain("a\u{1b}[31m\nb\u{202e}c"), shown);
        assert_eq!(plain("予定 1.json"), "予定 1.json");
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
