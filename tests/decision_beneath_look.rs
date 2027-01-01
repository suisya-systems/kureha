//! kureha#484: the program reads the decisions of an answer again before it writes which of them the
//! answer rests on. What the person forgot meanwhile is not shown there, neither when that read fails nor
//! when the forget comes in the middle of it.
//!
//! No makiba, no network, a scripted model; every decision is made up.

#[path = "common/decisions.rs"]
mod decisions;

use decisions::*;
use rusqlite::{Connection, ffi};
use std::ffi::{CStr, c_char, c_int, c_uint, c_void};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

const ASK: &str = "ごみっていつ出すんだっけ";
const STATE: &str = "-# 決めごとの記録から";
const UNREAD: &str = "記録を読み直せなかったため、AI に渡した決めごとは表示しません。";

/// A forget that waits for its moment.
struct Waiting {
    path: PathBuf,
    discord: Arc<StandIn>,
    /// How many messages there were before the answer.
    before: usize,
}

/// The moment is the next look whether the decisions are still kept. One test of this file sets it.
static FORGET: Mutex<Option<Waiting>> = Mutex::new(None);
/// At that moment: whether nothing of the answer was sent yet, and how the forget ended.
static CAME: Mutex<Option<(bool, bool, String)>> = Mutex::new(None);

// It works on the record alone and ends by itself.
#[allow(clippy::disallowed_methods)]
fn forget(path: &Path) -> (bool, String) {
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_kureha"))
        .args(["forget", "--decision", "1"])
        .env_clear()
        .env("HOME", path.parent().unwrap())
        .env("KUREHA_DB", path)
        .env("KUREHA_TIME_ZONE", "Asia/Tokyo")
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr).into_owned();
    (out.status.success(), err)
}

/// Runs before each statement of every connection opened after [`watch`].
unsafe extern "C" fn before(_: c_uint, _: *mut c_void, stmt: *mut c_void, _: *mut c_void) -> c_int {
    let sql = unsafe { ffi::sqlite3_sql(stmt.cast()) };
    if sql.is_null() {
        return 0;
    }
    let sql = unsafe { CStr::from_ptr(sql) }.to_string_lossy();
    if !sql.starts_with("SELECT EXISTS (SELECT 1 FROM decision") {
        return 0;
    }
    // Taken first: the forget's own statements are another process's.
    let waiting = FORGET.lock().unwrap().take();
    if let Some(w) = waiting {
        let unsent = w.discord.messages.lock().unwrap().len() == w.before;
        let (done, err) = forget(&w.path);
        *CAME.lock().unwrap() = Some((unsent, done, err));
    }
    0
}

unsafe extern "C" fn traced(
    db: *mut ffi::sqlite3,
    _: *mut *mut c_char,
    _: *const ffi::sqlite3_api_routines,
) -> c_int {
    let mask = ffi::SQLITE_TRACE_STMT as c_uint;
    unsafe { ffi::sqlite3_trace_v2(db, mask, Some(before), std::ptr::null_mut()) }
}

fn watch() {
    unsafe { rusqlite::auto_extension::register_auto_extension(traced) }.unwrap();
}

/// Each frame beneath an answer that rests on decision 1, `during` being done while the model is asked.
async fn frames(r: &Rig, during: Act) -> Vec<String> {
    r.bot.set_history(0, 0);
    let before = r.messages().len();
    *r.model.during.lock().unwrap() = Some(during);
    r.decide("はい\n{W} decision {\"used\":[1]}", ASK).await;
    let mut sent = r.messages().split_off(before);
    assert_eq!(sent.remove(0).text.trim_end(), "はい");
    sent.into_iter().map(|m| m.text).collect()
}

#[tokio::test(start_paused = true)]
async fn a_decision_forgotten_is_not_shown_when_the_record_cannot_be_read() {
    let r = rig("unread");
    r.confirmed().await;
    let path = r.path.clone();
    let during = Box::new(move || {
        let (done, err) = forget(&path);
        assert!(done, "{err}");
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch("ALTER TABLE decision RENAME TO decision_away")
            .unwrap();
    });
    assert_eq!(frames(&r, during).await, [format!("{STATE}\n{UNREAD}")]);
}

#[tokio::test(start_paused = true)]
async fn a_forget_in_the_middle_of_the_look_does_not_part_the_title_from_the_warning() {
    watch();
    let r = rig("between");
    r.confirmed().await;
    let waiting = Waiting {
        path: r.path.clone(),
        discord: r.discord.clone(),
        before: r.messages().len(),
    };
    let during = Box::new(move || *FORGET.lock().unwrap() = Some(waiting));
    let frames = frames(&r, during).await;
    let (unsent, done, err) = CAME.lock().unwrap().take().expect("the moment never came");
    assert!(unsent, "the look came only after the answer was sent");
    // Either it was done, or the look kept it out.
    assert!(done || err.contains("database is locked"), "{err}");
    assert_eq!(frames.len(), 1, "{frames:?}");
    // One look: the decision is there whole and no warning, or it is gone and only the warning.
    let title = frames[0].contains("ごみ出しの日");
    let warning = frames[0].contains("記録から消えました");
    assert!(title != warning, "{frames:?}");
}
