//! `kureha`: read makiba's pending entries once and record new observations of them.
//!
//! `kureha order`: the same, then print the pending list by arrival and ranked by what each
//! entry unblocks (the recording line goes to stderr).
//!
//! `kureha events [--since <time>]`: print what kureha did, from the event log in its DB.
//!
//! `kureha bot`: run the Discord bot (the person's DM only, with stop).
//!
//! `kureha schema proposal`: print the JSON schema of a proposal from the AI.
//!
//! The database is `$KUREHA_DB` when set, else `$XDG_STATE_HOME/kureha/kureha.db`, else
//! `$HOME/.local/state/kureha/kureha.db`.
//!
//! The bot reads `KUREHA_PERSON_ID`, `KUREHA_MODEL` (a JSON array) and the token file
//! (`KUREHA_DISCORD_TOKEN_FILE`, else `$XDG_CONFIG_HOME/kureha/discord-token`, which must be
//! readable by its owner alone).

use jiff::Timestamp;
use kureha::bot::{self, Bot, ChildModel, StderrLog};
use kureha::{Error, order, screen, store};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.as_slice() {
        [] => run(false),
        [a] if a == "order" => run(true),
        [a] if a == "bot" => run_bot(),
        [a] if a == "events" => run_events(None),
        [a, flag, t] if a == "events" && flag == "--since" => run_events(Some(t)),
        [a, b] if a == "schema" && b == "proposal" => print_proposal_schema(),
        _ => {
            eprintln!("usage: kureha [order | bot | events [--since <time>] | schema proposal]");
            return ExitCode::from(2);
        }
    };
    match result {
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

/// Prints the event log, one event per line: time, kind, reference, detail, tab-separated.
/// Times are absolute (RFC 3339, UTC); `--since` takes one as well.
fn run_events(since: Option<&String>) -> Result<(), Error> {
    let since: Option<Timestamp> = since
        .map(|t| {
            t.parse()
                .map_err(|e: jiff::Error| Error::Command(format!("--since {t:?}: {e}")))
        })
        .transpose()?;
    let conn = store::open(&db_path()?)?;
    let mut out = String::new();
    for e in store::events(&conn, since)? {
        out.push_str(&format!(
            "{}\t{}\t{}\t{}\n",
            e.at, e.kind, e.reference, e.detail
        ));
    }
    std::io::Write::write_all(&mut std::io::stdout().lock(), out.as_bytes())?;
    Ok(())
}

fn print_proposal_schema() -> Result<(), Error> {
    let text = serde_json::to_string_pretty(&kureha::proposal::schema())?;
    std::io::Write::write_all(
        &mut std::io::stdout().lock(),
        format!("{text}\n").as_bytes(),
    )?;
    Ok(())
}

fn run_bot() -> Result<(), Error> {
    let person = bot::config::person_id()?;
    let argv = bot::config::model_argv()?;
    let token = bot::config::read_token(&bot::config::token_path()?)?;
    let db = db_path()?;
    if let Some(dir) = db.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let conn = store::open(&db)?;
    let events = Arc::new(store::EventLog::open(&db)?);
    events.record(store::kind::START, "bot", "");
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let result = runtime.block_on(async move {
        let config = bot::Config {
            person,
            defer_after: Duration::from_millis(2500),
            stop_limit: Duration::from_secs(5),
        };
        let discord = Arc::new(bot::discord::SerenityDiscord::new(&token));
        let bot = Bot::with_events(
            config,
            discord,
            ChildModel::new(argv),
            Arc::new(StderrLog),
            events,
        );
        let announcer = bot.clone();
        let announce = tokio::spawn(async move {
            announcer
                .announce_loop(Arc::new(bot::MakibaSource), conn, Duration::from_secs(60))
                .await
        });
        let result = bot::discord::run(token, bot).await;
        announce.abort();
        result
    });
    // A `makiba screen model` read still running cannot be cancelled; do not wait for it.
    runtime.shutdown_timeout(Duration::from_secs(1));
    result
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
