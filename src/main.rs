//! `kureha`: read makiba's pending entries once and record new observations of them.
//!
//! `kureha order`: the same, then print the pending list by arrival and ranked by deadline and
//! dependencies (the recording line goes to stderr).
//!
//! The database is `$KUREHA_DB` when set, else `$XDG_STATE_HOME/kureha/kureha.db`, else
//! `$HOME/.local/state/kureha/kureha.db`.

use jiff::Timestamp;
use kureha::{Error, order, screen, store};
use std::path::PathBuf;
use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let show_order = match args.as_slice() {
        [] => false,
        [a] if a == "order" => true,
        _ => {
            eprintln!("usage: kureha [order]");
            return ExitCode::from(2);
        }
    };
    match run(show_order) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("kureha: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run(show_order: bool) -> Result<(), Error> {
    let db = db_path()?;
    if let Some(dir) = db.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let text = screen::read_from_makiba()?;
    let mut conn = store::open(&db)?;
    let added = store::import(&mut conn, &text, Timestamp::now())?;
    if show_order {
        eprintln!("recorded {added} new observation(s)");
        // A closed stdout (`kureha order | head`) is an error, not a panic.
        std::io::Write::write_all(
            &mut std::io::stdout().lock(),
            order::render(&screen::read(&text)?).as_bytes(),
        )?;
    } else {
        println!("recorded {added} new observation(s)");
    }
    Ok(())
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
