//! `kureha`: read makiba's pending entries once and record new observations of them.
//!
//! The database is `$KUREHA_DB` when set, else `$XDG_STATE_HOME/kureha/kureha.db`, else
//! `$HOME/.local/state/kureha/kureha.db`.

use jiff::Timestamp;
use kureha::{Error, screen, store};
use std::path::PathBuf;
use std::process::ExitCode;

fn main() -> ExitCode {
    match run() {
        Ok(added) => {
            println!("recorded {added} new observation(s)");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("kureha: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<usize, Error> {
    let db = db_path()?;
    if let Some(dir) = db.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let text = screen::read_from_makiba()?;
    let mut conn = store::open(&db)?;
    store::import(&mut conn, &text, Timestamp::now())
}

fn db_path() -> Result<PathBuf, Error> {
    let var = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty());
    if let Some(p) = var("KUREHA_DB") {
        return Ok(PathBuf::from(p));
    }
    let state = match (var("XDG_STATE_HOME"), var("HOME")) {
        (Some(s), _) => PathBuf::from(s),
        (None, Some(h)) => PathBuf::from(h).join(".local/state"),
        (None, None) => {
            return Err(Error::Command(
                "neither KUREHA_DB, XDG_STATE_HOME nor HOME is set".into(),
            ));
        }
    };
    Ok(state.join("kureha/kureha.db"))
}
