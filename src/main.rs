//! `kureha`: read makiba's pending entries once and record new observations of them.
//!
//! `kureha order`: the same, then print the pending list by arrival and ranked by what each
//! entry unblocks (the recording line goes to stderr).
//!
//! `kureha events [--since <time>]`: print what kureha did, from the event log in its DB.
//!
//! `kureha week [--json] [--until <time>]`: the last seven days' numbers, from the event log
//! only (no model call).
//!
//! `kureha checks`: per gate check, how many drafts it refused and how many of those the person
//! then sent unchanged; counts only.
//!
//! `kureha forget --before <time>`: delete the recorded DM conversation said before that time
//! and write one event with the count. When a confirmed decision would go with it, it deletes nothing,
//! names it and wants the same command with `--and-those <code>`, or with `--keep-those <code>` to keep
//! those that only a later talk made.
//!
//! `kureha forget --source <source> --ref <ref>`: delete one source row and what was derived from
//! it. When several stored mails have the file name `<ref>`, or only mails stored with a mark after
//! it, it deletes nothing and lists them; `--exact` takes the one stored under exactly `<ref>`.
//!
//! `kureha decisions`: list what the person decided, from the record. `kureha forget --decision
//! <number>` forgets one, with every answer that may hold its words. It first shows which decision has the
//! number and deletes nothing; it wants the same command with `--this <code>`, or with one of the two words
//! above when other confirmed decisions would go too.
//!
//! `kureha calendar`: list the events in the record, each with the ref that `kureha forget --source
//! calendar --ref <ref>` takes (`bot::calendar`).
//!
//! `kureha talk`: say whether the permission to ask an AI outside in a talk is in force; `kureha talk
//! offer` writes an offer of one, which allows nothing until the person presses on the local page, and
//! `kureha talk end` ends it (`bot::talk_permission`).
//!
//! `kureha bot`: run the Discord bot (the person's DM only, with stop). Its first act, before any
//! setting that may end the start, is to write the outside program's folder (`KUREHA_DESK_DIR`)
//! into the record, so that no model child ever reads it (kureha#341). When that folder alone cannot
//! be kept from the model, the bot runs without a model (kureha#335).
//!
//! `kureha folders`: list the folders the record keeps from the model; `kureha folders --open <number>`
//! shows what is in one and a code, and with `--code <code>` takes that one out of the record, by the
//! person's own hand and while no bot runs on it (`bot::folders`, kureha#342).
//!
//! `kureha doctor`: check, in one run, everything the bot needs to start; one line per check.
//!
//! `kureha pin set`: set the PIN that answers an entry which lets something through from Discord;
//! `kureha pin unlock`: turn the answer buttons on again after five wrong ones (`bot::pin`).
//!
//! `kureha service install`: write a systemd user unit that runs this executable's `bot` and
//! print the two `systemctl --user` lines to run; `kureha service uninstall` removes it. On macOS
//! it is a LaunchAgent and `launchctl` lines (`launchd.rs`), and the service runs
//! `kureha bot --env-file <path>`, which reads the settings file itself and logs to a file.
//!
//! `kureha schema proposal`: print the JSON schema of a proposal from the AI.
//!
//! `kureha --version`: print which release this file is, or that it is none (kureha#362). It opens
//! no record and reads no setting.
//!
//! The database is `$KUREHA_DB` when set, else `$XDG_STATE_HOME/kureha/kureha.db`, else
//! `$HOME/.local/state/kureha/kureha.db`.
//!
//! The bot reads `KUREHA_MAKIBA` (`on` connects makiba, `off` turns it off; unset, it is connected
//! when it was read before or is on `PATH`, see `makiba`), `KUREHA_DAILY_CAP` (model calls a day, default 200),
//! `KUREHA_MAIL_DAILY_CAP` (how many of them judging mail and writing drafts may take together,
//! default 120, at most three fifths of the day's cap),
//! `KUREHA_UNREADABLE_MINUTES` (how long makiba may stay unreadable before the person is told,
//! default 10), `KUREHA_TIME_ZONE` (the IANA zone a put-off to "tomorrow 9:00" is read in;
//! unset, the system's), `KUREHA_MAIL_DIR` (the Maildir folder the mail connector reads on a timer and at each morning-list time;
//! several, such as the inbox and the sent mail, as full paths separated by commas),
//! `KUREHA_MAIL_MINUTES` (minutes between reads of it, default 5),
//! `KUREHA_MAIL_WINDOW_DAYS` (default 30: mail whose `Date` is older is not stored when first read,
//! and a thread whose newest message is older is not listed as awaited),
//! `KUREHA_STALE_MINUTES` (how long a connector may go unread before the person is told, default 60),
//! `KUREHA_MAIL_SILENT_HOURS` (how long no new mail may arrive in any mail folder before the person
//! is told to check the program that fetches it, default 24), `KUREHA_MAIL_STATUS` (the file in
//! which that program says how its fetches went; with it the person is told when they stop or fail,
//! and not when no new mail arrives), `KUREHA_CALENDAR` (the file a program outside puts the fetched
//! events in: today's stand in the morning list),
//! `KUREHA_MAIL_SELF` (the person's own addresses, separated by commas; with none, no reply is
//! awaited and no thread is judged as needing a reply), `KUREHA_AWAITED_DAYS` (default 3: days without an answer before a thread is listed
//! as awaited), `KUREHA_BODY_DAYS` (default 30: days after which a mail body is emptied,
//! and the text of a request that came to its state then), `KUREHA_PERSON_ID`,
//! `KUREHA_MODEL` (a JSON array; the bot does not start unless it turns the CLI's tools off),
//! `KUREHA_MODEL_NO_TOOLS` (program names, separated by commas, that the person declares as models without
//! tools of their own; never for `claude`), `KUREHA_MODEL_API_HOSTS` (the hosts the model child may
//! reach, through the bot's relay only, separated by commas; default `api.anthropic.com`),
//! `KUREHA_MODEL_ENV` (variables passed to the model child, separated by commas, such as its
//! CLI's credential: the child's `HOME` is a fresh folder of its own) and the token file
//! (`KUREHA_DISCORD_TOKEN_FILE`, else `$XDG_CONFIG_HOME/kureha/discord-token`, which must be
//! readable by its owner alone). `KUREHA_PAGE_PORT` is the first of the four loopback ports the pages
//! listen at; unset, the system picks them.
//! After each timer read of the mail the bot asks the model which new threads need a reply and
//! writes a matter for each (`bot::needs_reply`); the morning list names the open ones. It then
//! has a draft written for each matter that has none (`bot::draft`) and offers it for approval.

use jiff::Timestamp;
use kureha::bot::decision::Others;
use kureha::bot::{self, ChildModel, StderrLog, talk_permission};
use kureha::{Error, doctor, launchd, makiba, order, screen, store};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // Before anything else: it sets the environment, which needs this to be the only thread.
    if cfg!(target_os = "macos")
        && let [a, flag, path] = args.as_slice()
        && a == "bot"
        && flag == "--env-file"
    {
        return run_service_bot(Path::new(path));
    }
    if let [a, what] = args.as_slice()
        && a == "pin"
        && let Some(code) = bot::pin::run(what)
    {
        return code;
    }
    if let [a, rest @ ..] = args.as_slice()
        && a == "folders"
        && let Some(code) = bot::folders(rest)
    {
        return code;
    }
    let result = match args.as_slice() {
        [] => run(false),
        [a] if a == "order" => run(true),
        // The record is this bot's before anything is written into it (kureha#429).
        [a] if a == "bot" => kureha::service::hold_early().and_then(|note| {
            if note {
                say(&bot::isolate::Isolation::note_desk_folders());
            }
            run_bot()
        }),
        [a] if a == "doctor" => return run_doctor(),
        [a] if a == "events" => run_events(None),
        [a, flag, t] if a == "events" && flag == "--since" => run_events(Some(t)),
        [a, rest @ ..] if a == "week" => run_week(rest),
        [a] if a == "spend" => db_path().and_then(|db| bot::money::print_spend(&db)),
        [a] if a == "sends" => db_path().and_then(|db| bot::sender::print_sends(&db)),
        [a] if a == "checks" => db_path().and_then(|db| bot::checked::print(&db)),
        [a] if a == "ready" => db_path().and_then(|p| bot::readiness::run(&p, Timestamp::now())),
        [a] if a == "decisions" => run_decisions(),
        [a] if a == "calendar" => run_calendar(),
        [a, flag, what] if a == "forget" && (flag == "--before" || flag == "--decision") => {
            run_forget(flag, what, Others::Unsaid)
        }
        [a, flag, what, others, code]
            if a == "forget"
                && (flag == "--before" || flag == "--decision")
                && (others == "--and-those" || others == "--keep-those") =>
        {
            let others = match others.as_str() {
                "--keep-those" => Others::Keep(code),
                _ => Others::Go(code),
            };
            run_forget(flag, what, others)
        }
        [a, flag, what, this, code]
            if a == "forget" && flag == "--decision" && this == "--this" =>
        {
            run_forget(flag, what, Others::This(code))
        }
        [a, f1, s, f2, r] if a == "forget" && f1 == "--source" && f2 == "--ref" => {
            db_path().and_then(|p| bot::forget::run(&p, s, r, false))
        }
        [a, f1, s, f2, r, f3]
            if a == "forget" && f1 == "--source" && f2 == "--ref" && f3 == "--exact" =>
        {
            db_path().and_then(|p| bot::forget::run(&p, s, r, true))
        }
        [a] if a == "talk" => talk_permission::show(&desk_caller()),
        [a, b, bounds @ ..] if a == "talk" && b == "offer" => {
            talk_permission::offer(bounds, &desk_caller())
        }
        [a, b] if a == "talk" && b == "end" => talk_permission::end_by_command(),
        [a, b] if a == "schema" && b == "proposal" => print_proposal_schema(),
        [a] if a == "--version" => print_version(),
        [a, b] if a == "service" && b == "install" => service_install(),
        [a, b] if a == "service" && b == "uninstall" => service_uninstall(),
        _ => {
            eprintln!(
                "usage: kureha [order | bot | doctor | events [--since <time>] | \
                 week [--json] [--until <time>] | ready | decisions | calendar | forget (--before <time> | --decision <number>) [--and-those <code> | --keep-those <code>] | \
                 forget --decision <number> --this <code> | \
                 forget --source <source> --ref <ref> [--exact] | \
                 folders [--open <number> [--code <code>]] | \
                 talk [offer --days <n> --minutes <n> --cost <amount> --month <amount> --chars <n> | end] | spend | sends | checks | pin set | pin unlock | schema proposal | service install | \
                 service uninstall | --version]"
            );
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("kureha: {e}");
            kureha::service::wait_if_refused(false);
            ExitCode::FAILURE
        }
    }
}

fn run(show_order: bool) -> Result<(), Error> {
    let db = db_path()?;
    if let Some(dir) = db.parent() {
        std::fs::create_dir_all(dir)?;
    }
    // Opened before the read: what is turned off or back meanwhile is seen (kureha#411).
    let mut conn = store::open(&db)?;
    let (text, added) = store::import_read(&mut conn, screen::read_from_makiba)?;
    // A read that showed no entry leaves nothing else behind (kureha#360).
    makiba::mark_read(&conn)?;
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

/// Takes each of `names` that this shell's environment does not set from the settings file the
/// service reads, so that a command run by hand counts with the bot's settings. A variable set to
/// nothing is set: the file does not override it. No other variable of the file is taken. With no
/// such file nothing changes; one that does not read is said.
fn take_settings(names: &[&str]) {
    let missing: Vec<&str> = names
        .iter()
        .copied()
        .filter(|n| std::env::var_os(n).is_none())
        .collect();
    let Ok(path) = doctor::service_env_file() else {
        return;
    };
    if missing.is_empty() || !path.exists() {
        return;
    }
    match launchd::read_env_file(&path) {
        Ok(vars) => {
            for (name, value) in vars {
                if missing.contains(&name.as_str()) {
                    // SAFETY: called from `main`'s own thread, before any other is started.
                    unsafe { std::env::set_var(name, value) };
                }
            }
        }
        Err(e) => eprintln!("kureha: {e}"),
    }
}

/// Prints the seven days up to now (or `--until`), from the record only; no model is called.
fn run_week(args: &[String]) -> Result<(), Error> {
    take_settings(&[
        bot::awaited::SELF_SETTING,
        "KUREHA_TIME_ZONE",
        makiba::SETTING,
        bot::mail::SETTING,
    ]);
    let (mut json, mut until) = (false, Timestamp::now());
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--json" => json = true,
            "--until" => {
                let t = it
                    .next()
                    .ok_or_else(|| Error::Command("--until needs a time".into()))?;
                until = t
                    .parse()
                    .map_err(|e: jiff::Error| Error::Command(format!("--until {t:?}: {e}")))?;
            }
            other => return Err(Error::Command(format!("week: unknown argument {other:?}"))),
        }
    }
    let zone = bot::config::time_zone()?;
    let conn = store::open(&db_path()?)?;
    let week = kureha::week::compute(&store::events(&conn, None)?, until);
    let numbers = bot::weekly::numbers(&conn, &week, &bot::awaited::self_addrs(), &zone)?;
    let text = if json {
        format!(
            "{}\n",
            serde_json::to_string_pretty(&kureha::week::to_json(&week))?
        )
    } else {
        kureha::week::render(&week, &zone, makiba::here(&conn)?)
    };
    let mail = bot::weekly::shows_mail(&conn, &numbers, bot::mail::setting().is_some())?;
    let text = bot::weekly::append(&numbers, mail, json, text)?;
    let text = bot::track::append(&conn, &week, json, text)?;
    std::io::Write::write_all(&mut std::io::stdout().lock(), text.as_bytes())?;
    Ok(())
}

/// What runs the outside program's command.
fn desk_caller() -> bot::desk::Caller {
    bot::desk::Caller::new(Arc::new(StderrLog))
}

/// Prints what the person decided, from the record only.
fn run_decisions() -> Result<(), Error> {
    take_settings(&["KUREHA_TIME_ZONE"]);
    bot::decision::print(&db_path()?, &bot::config::time_zone()?)
}

/// Prints the events in the record, from the record only.
fn run_calendar() -> Result<(), Error> {
    take_settings(&["KUREHA_TIME_ZONE"]);
    bot::calendar::print(&db_path()?, &bot::config::time_zone()?)
}

/// `kureha forget --before <time>` or `--decision <number>`.
fn run_forget(flag: &str, what: &str, others: Others) -> Result<(), Error> {
    if flag == "--before" {
        return forget_before(what, others);
    }
    take_settings(&["KUREHA_TIME_ZONE"]);
    bot::forget::run_decision(&db_path()?, what, others, &bot::config::time_zone()?)
}

/// Deletes the recorded utterances said before `<time>` (RFC 3339) and the reminders asked for
/// before it, empties the waiting "about you" rows made from a message that is gone, and writes one
/// `forget` event with the count. Then it empties the text of the requests made before it. When a
/// confirmed decision was made from one of these utterances, or may hold the words of one that was, it
/// does none of this and asks, unless `others` has the code it showed for exactly these decisions.
fn forget_before(before: &str, others: Others) -> Result<(), Error> {
    let before: Timestamp = before
        .parse()
        .map_err(|e: jiff::Error| Error::Command(format!("--before {before:?}: {e}")))?;
    let mut conn = store::open(&db_path()?)?;
    let forgot = match store::forget_talk(&mut conn, before, Timestamp::now(), others)? {
        store::Before::Done(forgot) => forgot,
        store::Before::Asks(reached) => {
            let asking = bot::forget::Asking::Before(before);
            let again = others != Others::Unsaid;
            print!(
                "{}",
                bot::forget::decisions_ask_words(&reached, asking, again)
            );
            return Err(Error::Command("nothing was forgotten yet".into()));
        }
    };
    let (count, handed) = (forgot.utterances, forgot.handed);
    println!("forgot {count} utterance(s) said before {before}");
    if forgot.reminders > 0 {
        let n = forgot.reminders;
        let to_come = match forgot.to_come {
            0 => String::new(),
            n => format!(
                "このうち {n}件は、まだ時刻が来ていませんでした。もうお知らせしません（いま送信中の DM があれば、それだけは届くことがあります）。"
            ),
        };
        println!("お知らせ {n}件も削除しました。{to_come}");
    }
    if forgot.lists > 0 {
        println!("送信中の朝の一覧があれば、それだけは届くことがあります。");
    }
    // The DM conversation was handed to the model before it was recorded as such (kureha#181), so
    // "none" can only be said of the record.
    if handed.is_empty() {
        println!("記録のうえでは、この内容は、モデル提供元には渡していません。");
    } else {
        let may = match forgot.decisions.as_slice() {
            [] => "",
            _ => bot::forget::MAY_HOLD,
        };
        println!("{}{may}", bot::forget::handed_words(&handed));
    }
    println!(
        "この記録ができる前に渡した分は、記録がないため、ここには出ません。モデル提供元に渡した会話は、これより前のものも含め、kureha からは削除できません。"
    );
    // Below the lines on the provider: what those say was not handed over is the messages.
    if forgot.waiting > 0 {
        println!("{}", bot::about_you_ask::emptied_words(forgot.waiting));
    }
    print!(
        "{}",
        bot::forget::decision_words(
            &forgot.decisions,
            &forgot.kept,
            &forgot.replaced,
            forgot.answers
        )
    );
    // In a transaction of its own (kureha#374): what is above is done, whatever becomes of it.
    match bot::request::forget_before(&conn, before, Timestamp::now()) {
        Ok(erased) => print!("{}", bot::forget::request_words(&erased)),
        Err(e) => {
            println!("{}", bot::forget::REQUESTS_FAILED);
            return Err(e);
        }
    }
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

/// The release's name is given when the file is built, by the workflow that makes the release
/// (`docs/release.md`), so a build of anything else cannot pass for one.
fn print_version() -> Result<(), Error> {
    let line = match option_env!("RELEASED_AS") {
        Some(name) if !name.is_empty() => format!("kureha {name}\n"),
        _ => format!(
            "kureha {} (not a release build)\n",
            env!("CARGO_PKG_VERSION")
        ),
    };
    std::io::Write::write_all(&mut std::io::stdout().lock(), line.as_bytes())?;
    Ok(())
}

fn say(lines: &[String]) {
    for line in lines {
        eprintln!("kureha: {line}");
    }
}

/// The bot as launchd starts it: the settings file's values first (on the only thread), then the
/// record for this bot (kureha#429), then the outside program's folder into the record
/// (kureha#341), since a log that does not open ends the start, then the log, and only then
/// anything that is said.
fn run_service_bot(env_file: &Path) -> ExitCode {
    let log = launchd::log_file_in(std::env::var_os("HOME"));
    let settings = launchd::read_env_file(env_file);
    let mut noted = Vec::new();
    let mut held = Ok(());
    if let Ok(vars) = &settings {
        for (name, value) in vars {
            // SAFETY: called from `main` before any thread is started.
            unsafe { std::env::set_var(name, value) };
        }
        match kureha::service::hold_early() {
            // It may leave a thread behind: no variable is set after it.
            Ok(true) => noted = bot::isolate::Isolation::note_desk_folders(),
            Ok(false) => {}
            Err(e) => held = Err(e),
        }
    }
    let _guard = match log.and_then(|path| {
        let log = launchd::BoundedLog::open(&path, launchd::LOG_LIMIT)?;
        Ok(launchd::redirect(log)?)
    }) {
        Ok(guard) => guard,
        Err(e) => {
            say(&noted);
            eprintln!("kureha: {e}");
            return ExitCode::FAILURE;
        }
    };
    say(&noted);
    match settings.and(held).and_then(|()| run_bot()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("kureha: {e}");
            kureha::service::wait_if_refused(true);
            ExitCode::FAILURE
        }
    }
}

fn uid() -> u32 {
    // SAFETY: `getuid` takes nothing and cannot fail.
    unsafe { libc::getuid() }
}

fn service_install() -> Result<(), Error> {
    let exe = std::env::current_exe()?;
    let env_file = kureha::service::env_file()?;
    let said = if cfg!(target_os = "macos") {
        let home = std::env::var_os("HOME");
        launchd::install(
            &launchd::plist_file_in(home.clone())?,
            &exe,
            &env_file,
            &launchd::log_file_in(home)?,
            uid(),
        )?
    } else {
        kureha::service::install(
            Path::new("/run/systemd"),
            &kureha::service::unit_file()?,
            &exe,
            &env_file,
        )?
    };
    print!("{said}");
    Ok(())
}

fn service_uninstall() -> Result<(), Error> {
    if cfg!(target_os = "macos") {
        let plist = launchd::plist_file_in(std::env::var_os("HOME"))?;
        print!("{}", launchd::uninstall(&plist, uid())?);
        return Ok(());
    }
    let unit = kureha::service::unit_file()?;
    kureha::service::uninstall(&unit)?;
    println!(
        "removed {}\nrun: systemctl --user disable --now kureha.service; systemctl --user daemon-reload",
        unit.display()
    );
    Ok(())
}

fn run_bot() -> Result<(), Error> {
    // First of all: a model command not read as tools-off is refused before any other setting is
    // read or anything is started (kureha#161). Two things came before, in `main`: the record was
    // taken for this bot (kureha#429), and there was a look at it and, when the outside program's
    // folder was ever given, the write of its path (kureha#341). They start nothing that lasts and
    // read no token.
    let argv = bot::config::model_argv()?;
    if let Some(line) = kureha::model_tools::refusal(&argv, &bot::config::model_no_tools()) {
        return Err(Error::Config(line));
    }
    let person = bot::config::person_id()?;
    let api_hosts = bot::config::model_api_hosts()?;
    let model_env = bot::config::model_env()?;
    let token = bot::config::read_token(&bot::config::token_path()?)?;
    let daily_cap = bot::config::daily_cap()?;
    let mail_daily_cap = bot::config::mail_daily_cap()?;
    let unreadable_limit = bot::config::unreadable_limit()?;
    let zone = bot::config::time_zone()?;
    let (history_turns, history_chars) = bot::config::history_limits()?;
    let (decisions_found, decisions_chars) = bot::config::decision_limits()?;
    let list_times = bot::config::list_times()?;
    let time_words = bot::config::time_words()?;
    let non_urgent_cap = bot::config::non_urgent_cap()?;
    let awaited = bot::awaited::Settings::from_env()?;
    let mail_interval = bot::config::mail_interval()?;
    let mail_window = bot::config::mail_window()?;
    let stale_limit = bot::config::stale_limit()?;
    let mail_silent_limit = bot::config::mail_silent_limit()?;
    // A wrong one turns off look-ups alone, never the start (kureha#318).
    let look_ups = bot::desk::at_start(&StderrLog);
    let db = db_path()?;
    if let Some(dir) = db.parent() {
        std::fs::create_dir_all(dir)?;
    }
    // Held already, unless this start found no folder for the record.
    kureha::service::hold_record(&db)?;
    let conn = store::open(&db)?;
    bot::expire::spawn(db.clone(), bot::expire::days()?);
    // Follows the jobs of the record, with look-ups off as well (kureha#390).
    let caller = desk_caller();
    let jobs = bot::job::Jobs::new(&db, look_ups, zone.clone(), caller, Arc::new(StderrLog))?
        .with_month(bot::desk::month_at_start())
        .spawn();
    let events = Arc::new(store::EventLog::open(&db)?);
    events.record(store::kind::START, "bot", "");
    // Once, before any loop: what is not connected is no fault, and nothing is told of it
    // (kureha#360).
    let (makiba, connected) = makiba::at_start(
        &events,
        std::env::var_os(makiba::SETTING).as_deref(),
        &std::env::var_os("PATH").unwrap_or_default(),
        awaited.mail_dir.is_some(),
    )?;
    let calendar = bot::config::calendar();
    let mut connected = connected;
    connected[0] = bot::calendar::named(&connected[0], calendar.is_some());
    say(&connected);
    let mail_status = bot::config::mail_status();
    if let Some(line) = bot::mail_fetch::unused(mail_status.as_deref(), awaited.mail_dir.is_some())
    {
        say(&[line]);
    }
    bot::ladder::on_start(&conn, &argv, Timestamp::now())?;
    bot::weekly::on_start(&conn, Timestamp::now())?;
    let events_for_backup = Arc::clone(&events);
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
        let isolated = bot::isolate::Isolation::for_bot_or_no_model()?;
        let child = |isolation| {
            let bound = bot::netns::Bound::for_bot(api_hosts.clone())?;
            // Said here, before `bot::start` reads the money caps: scripts/release-check.sh
            // requires this line of the start (kureha#469).
            eprintln!(
                "kureha bot: モデルの子プロセスのネットワーク制限が、試しの子プロセスで効くことを\
                 確かめました（つながるのは {} だけ）。",
                bound.hosts().join(", ")
            );
            Ok(ChildModel::isolated(argv, isolation)
                .with_bound(bound)
                .with_env(model_env))
        };
        let log = Arc::new(StderrLog);
        let bot = bot::start(isolated, child, config, discord, &db, log, events)?;
        bot.set_makiba_connected(makiba);
        match bot::config::answer_buttons() {
            // An answer goes to makiba: with it not connected there is none to press.
            Ok(true) if !makiba => {}
            Ok(true) => {
                bot.set_answer_buttons(Some(Arc::new(bot::answer::MakibaCommand::new())));
            }
            Ok(false) => {}
            Err(v) => eprintln!("kureha bot: KUREHA_ANSWER_BUTTONS is {v:?}, not `on`: no buttons"),
        }
        bot::to_makiba::set_on(&bot, makiba, Arc::new(StderrLog));
        bot.set_look_ups(jobs);
        bot.set_page_port(bot::config::page_port());
        bot.set_daily_cap(daily_cap);
        bot.set_mail_share(mail_daily_cap);
        bot.set_unreadable_limit(unreadable_limit);
        bot.set_time_zone(zone);
        bot.set_history(history_turns, history_chars);
        bot.set_decision_limits(decisions_found, decisions_chars);
        bot.set_list_times(list_times);
        bot.set_time_words(time_words);
        bot.set_non_urgent_cap(non_urgent_cap);
        bot.set_awaited(awaited);
        bot.set_mail_interval(mail_interval);
        bot.set_mail_window(mail_window);
        bot.set_stale_limit(stale_limit);
        bot.set_mail_silent_limit(mail_silent_limit);
        bot.set_mail_status(mail_status);
        bot.set_calendar(calendar);
        bot.set_handover_model(
            std::env::var("KUREHA_MODEL_NAME")
                .ok()
                .filter(|m| !m.is_empty()),
        );
        let refusals = bot.clone();
        let egress = tokio::spawn(async move { refusals.egress_loop(api_hosts).await });
        let mailer = bot.clone();
        let mail = tokio::spawn(async move { mailer.mail_loop().await });
        let reader = bot.clone();
        let calendar = tokio::spawn(async move { reader.calendar_loop().await });
        tokio::spawn(bot::page::run(bot.clone(), db.clone()));
        tokio::spawn(bot::about_you::run(bot.clone(), db.clone()));
        tokio::spawn(bot::approval::run(bot.clone(), db.clone()));
        tokio::spawn(bot::methods::run(bot.clone(), db.clone()));
        tokio::spawn(bot::gate::run(bot.clone()));
        // With requests off as well: it ends the cards that wait and tells what was left on its way.
        let asker = bot.clone();
        tokio::spawn(async move { asker.request_loop().await });
        let keeper = bot.clone();
        tokio::spawn(async move { keeper.decision_loop().await });
        let promiser = bot.clone();
        let promises = tokio::spawn(async move { promiser.promise_loop().await });
        let lister = bot.clone();
        let morning =
            tokio::spawn(async move { lister.morning_loop(Arc::new(bot::MakibaSource)).await });
        let noticer = bot.clone();
        let notice_db = db.clone();
        let notices = tokio::spawn(async move {
            noticer
                .notice_loop(Arc::new(bot::MakibaSource), notice_db)
                .await
        });
        let announcer = bot.clone();
        let announce = tokio::spawn(async move {
            announcer
                .announce_loop(Arc::new(bot::MakibaSource), conn, Duration::from_secs(60))
                .await
        });
        let money_bot = bot.clone();
        let money_db = db.clone();
        let money = tokio::spawn(async move { money_bot.money_loop(money_db).await });
        let teller = bot.clone();
        let no_model = tokio::spawn(async move { teller.no_model_loop().await });
        let pin_bot = bot.clone();
        let pin = tokio::spawn(async move { pin_bot.pin_loop().await });
        let asker = bot.clone();
        let look_ups = tokio::spawn(async move { asker.look_up_loop().await });
        let backup = tokio::spawn(kureha::backup::daily_loop(
            db,
            events_for_backup,
            Duration::from_secs(600),
        ));
        let result = bot::discord::run(token, bot).await;
        announce.abort();
        promises.abort();
        morning.abort();
        mail.abort();
        calendar.abort();
        notices.abort();
        money.abort();
        no_model.abort();
        pin.abort();
        look_ups.abort();
        backup.abort();
        egress.abort();
        result
    });
    // A `makiba screen model` read still running cannot be cancelled; do not wait for it.
    runtime.shutdown_timeout(Duration::from_secs(1));
    result
}

fn db_path() -> Result<PathBuf, Error> {
    store::db_path()
}

/// Prints one line per check, all of them; fails when any check failed.
fn run_doctor() -> ExitCode {
    let checks = doctor::run();
    for c in &checks {
        println!("{}", c.line());
    }
    if checks.iter().all(doctor::Check::passed) {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
