//! kureha#257: `kureha doctor` fails for every setting for which `kureha bot` refuses to start, for
//! the service's settings file and for the shell's settings. The list of refusals is read from the
//! source that refuses, so that a new one without a case fails here.

mod common;

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

/// What no line of `doctor` may repeat of a value of the settings file, on Linux.
const MARK: &str = "value257";

/// Every fallible step of `run_bot`, as written there without white space and with its strings
/// emptied, and the settings for whose value it refuses the start; none for a step that no setting's
/// value decides alone (the database's settings are under `db_path`). A step that is not here fails
/// the test.
const STEPS: &[(&str, &[&str])] = &[
    ("bot::config::model_argv()?", &["KUREHA_MODEL"]),
    ("returnErr(Error::Config(line))", &["KUREHA_MODEL"]),
    ("bot::config::person_id()?", &["KUREHA_PERSON_ID"]),
    (
        "bot::config::model_api_hosts()?",
        &["KUREHA_MODEL_API_HOSTS"],
    ),
    ("bot::config::model_env()?", &["KUREHA_MODEL_ENV"]),
    (
        "bot::config::read_token(&bot::config::token_path()?)?",
        &["KUREHA_DISCORD_TOKEN_FILE"],
    ),
    ("bot::config::daily_cap()?", &["KUREHA_DAILY_CAP"]),
    ("bot::config::mail_daily_cap()?", &["KUREHA_MAIL_DAILY_CAP"]),
    (
        "bot::config::unreadable_limit()?",
        &["KUREHA_UNREADABLE_MINUTES"],
    ),
    ("bot::config::time_zone()?", &["KUREHA_TIME_ZONE"]),
    (
        "bot::config::history_limits()?",
        &["KUREHA_HISTORY_TURNS", "KUREHA_HISTORY_CHARS"],
    ),
    (
        "bot::config::decision_limits()?",
        &["KUREHA_DECISIONS_FOUND", "KUREHA_DECISIONS_CHARS"],
    ),
    ("bot::config::list_times()?", &["KUREHA_LIST_TIMES"]),
    (
        "bot::config::time_words()?",
        &[
            "KUREHA_TIME_MORNING",
            "KUREHA_TIME_NOON",
            "KUREHA_TIME_EVENING",
            "KUREHA_TIME_NIGHT",
        ],
    ),
    ("bot::config::non_urgent_cap()?", &["KUREHA_NON_URGENT_CAP"]),
    (
        "bot::awaited::Settings::from_env()?",
        &["KUREHA_AWAITED_DAYS"],
    ),
    ("bot::config::mail_interval()?", &["KUREHA_MAIL_MINUTES"]),
    ("bot::config::mail_window()?", &["KUREHA_MAIL_WINDOW_DAYS"]),
    ("bot::config::stale_limit()?", &["KUREHA_STALE_MINUTES"]),
    (
        "bot::config::mail_silent_limit()?",
        &["KUREHA_MAIL_SILENT_HOURS"],
    ),
    ("db_path()?", &["KUREHA_DB", "XDG_STATE_HOME", "HOME"]),
    ("std::fs::create_dir_all(dir)?", &[]),
    ("kureha::service::hold_record(&db)?", &[]),
    ("store::open(&db)?", &[]),
    ("bot::expire::days()?", &["KUREHA_BODY_DAYS"]),
    (
        "bot::job::Jobs::new(&db,look_ups,zone.clone(),caller,Arc::new(StderrLog))?",
        &[],
    ),
    ("store::EventLog::open(&db)?", &[]),
    (
        "makiba::at_start(&events,std::env::var_os(makiba::SETTING).as_deref(),\
         &std::env::var_os(\"\").unwrap_or_default(),awaited.mail_dir.is_some(),)?",
        &[],
    ),
    ("bot::ladder::on_start(&conn,&argv,Timestamp::now())?", &[]),
    ("bot::weekly::on_start(&conn,Timestamp::now())?", &[]),
    // The runtime reads a setting of its own (`TOKIO_WORKER_THREADS`) and ends the start by it.
    (".build()?", &["TOKIO_WORKER_THREADS"]),
    ("bot::isolate::Isolation::for_bot_or_no_model()?", &[]),
    ("bot::netns::Bound::for_bot(api_hosts.clone())?", &[]),
    (
        "bot::start(isolated,child,config,discord,&db,log,events)?",
        &[
            "KUREHA_MONEY_CAP_DAY",
            "KUREHA_MONEY_CAP_MONTH",
            "KUREHA_MODEL_PRICES",
        ],
    ),
    // A format of the answer buttons' line, which refuses nothing.
    ("eprintln!(\"\")", &[]),
];

/// The settings whose value never refuses the start: what each turns on is turned off, or said, and
/// the rest runs.
const NEVER: &[&str] = &[
    "KUREHA_ANSWER_BUTTONS",
    "KUREHA_CALENDAR",
    "KUREHA_DESK",
    "KUREHA_DESK_CURRENCY",
    "KUREHA_DESK_DIR",
    "KUREHA_DESK_JOB_COST",
    "KUREHA_DESK_JOB_MINUTES",
    "KUREHA_DESK_MONTH_COST",
    "KUREHA_DESK_STOP_HOURS",
    "KUREHA_DESK_STOP_WORK_MINUTES",
    "KUREHA_DESK_WAIT_HOURS",
    "KUREHA_MAIL_DIR",
    "KUREHA_MAIL_SELF",
    "KUREHA_MAIL_STATUS",
    "KUREHA_MAKIBA",
    "KUREHA_MAKIBA_REQUESTS",
    "KUREHA_MODEL_NAME",
    "KUREHA_MODEL_NO_TOOLS",
    "KUREHA_MONEY_CURRENCY",
    "KUREHA_PAGE_PORT",
    "KUREHA_READY_LOST",
    "KUREHA_READY_MEDIAN_SECONDS",
    "KUREHA_READY_RESTARTS",
    "KUREHA_READY_TOLD",
    "KUREHA_STALLED_HOURS",
];

/// One refused value: the setting, the value (`{d}` is the test's folder), what else the settings
/// hold with it, and what the output may not repeat of it.
struct Case {
    name: &'static str,
    value: &'static str,
    with: &'static [(&'static str, &'static str)],
    secret: &'static str,
}

const fn case(name: &'static str, value: &'static str) -> Case {
    Case {
        name,
        value,
        with: &[],
        secret: MARK,
    }
}

const CASES: &[Case] = &[
    case("KUREHA_MODEL", "value257"),
    // Read as on, and read as "cannot tell": the bot refuses both.
    case(
        "KUREHA_MODEL",
        r#"["claude","-p","--tools","Bash,value257"]"#,
    ),
    case("KUREHA_MODEL", r#"["wrapper-value257"]"#),
    case("KUREHA_PERSON_ID", "value257"),
    case("KUREHA_MODEL_API_HOSTS", "value257:443"),
    case("KUREHA_MODEL_ENV", "value257-x"),
    case("KUREHA_DISCORD_TOKEN_FILE", "/nowhere/value257"),
    case("KUREHA_MONEY_CAP_DAY", "value257"),
    case("KUREHA_MONEY_CAP_MONTH", "value257"),
    case("KUREHA_MODEL_PRICES", "value257"),
    case("KUREHA_DAILY_CAP", "value257"),
    case("KUREHA_MAIL_DAILY_CAP", "value257"),
    case("KUREHA_UNREADABLE_MINUTES", "value257"),
    case("KUREHA_TIME_ZONE", "Nowhere/value257"),
    case("KUREHA_HISTORY_TURNS", "value257"),
    case("KUREHA_HISTORY_CHARS", "value257"),
    case("KUREHA_DECISIONS_FOUND", "value257"),
    case("KUREHA_DECISIONS_CHARS", "value257"),
    case("KUREHA_LIST_TIMES", "value257"),
    case("KUREHA_TIME_MORNING", "value257"),
    case("KUREHA_TIME_NOON", "value257"),
    case("KUREHA_TIME_EVENING", "value257"),
    case("KUREHA_TIME_NIGHT", "value257"),
    // Each reads; noon is not later than the morning.
    Case {
        name: "KUREHA_TIME_NOON",
        value: "03:47",
        with: &[],
        secret: "03:47",
    },
    case("KUREHA_NON_URGENT_CAP", "value257"),
    case("KUREHA_AWAITED_DAYS", "value257"),
    case("KUREHA_MAIL_MINUTES", "value257"),
    case("KUREHA_MAIL_WINDOW_DAYS", "value257"),
    case("KUREHA_STALE_MINUTES", "value257"),
    case("KUREHA_MAIL_SILENT_HOURS", "value257"),
    case("KUREHA_BODY_DAYS", "value257"),
    case("TOKIO_WORKER_THREADS", "value257"),
    // A folder is no database.
    case("KUREHA_DB", "{d}/folder-value257"),
    Case {
        name: "KUREHA_DB",
        value: ":memory:",
        with: &[],
        secret: ":memory:",
    },
    case("KUREHA_DB", "file:value257"),
    // Nothing can be made under a plain file.
    case("XDG_STATE_HOME", "{d}/plain-value257"),
    Case {
        name: "HOME",
        value: "{d}/plain-value257",
        with: &[(
            "KUREHA_DISCORD_TOKEN_FILE",
            "{d}/.config/kureha/discord-token",
        )],
        secret: MARK,
    },
];

fn source(path: &str) -> String {
    std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(path)).unwrap()
}

/// `text` without its `//` comments and with every string emptied.
fn bare(text: &str) -> String {
    let mut out = String::new();
    for line in text.lines() {
        let mut chars = line.chars().peekable();
        let mut quoted = false;
        while let Some(c) = chars.next() {
            match c {
                '\\' if quoted => {
                    chars.next();
                }
                '"' => {
                    quoted = !quoted;
                    out.push(c);
                }
                '/' if !quoted && chars.peek() == Some(&'/') => break,
                _ if quoted => {}
                _ => out.push(c),
            }
        }
    }
    out.split_whitespace().collect()
}

/// Every `"KUREHA_..."` of the files under `dir`.
fn named(dir: &Path, into: &mut std::collections::BTreeSet<String>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            named(&path, into);
            continue;
        }
        let text = std::fs::read_to_string(&path).unwrap();
        for part in text.split("\"KUREHA_").skip(1) {
            let name: String = part
                .chars()
                .take_while(|c| c.is_ascii_uppercase() || *c == '_')
                .collect();
            if part[name.len()..].starts_with('"') {
                into.insert(format!("KUREHA_{name}"));
            }
        }
    }
}

/// What of the refusals has no case.
fn uncovered() -> Vec<String> {
    let mut wrong = Vec::new();
    let main = source("src/main.rs");
    let start = main.find("\nfn run_bot()").expect("run_bot");
    let end = start + main[start..].find("\n}\n").expect("the end of run_bot");
    let mut body = bare(&main[start..end]);
    for (step, names) in STEPS {
        let step: String = step.split_whitespace().collect();
        if body.contains(&step) {
            body = body.replacen(&step, "", 1);
        } else if !step.starts_with("eprintln!") {
            wrong.push(format!("run_bot has no step {step}"));
        }
        for name in *names {
            if !CASES.iter().any(|c| c.name == *name) {
                wrong.push(format!("{name} refuses the start and has no case"));
            }
        }
    }
    for (at, _) in body
        .match_indices('?')
        .chain(body.match_indices("returnErr"))
    {
        let from = body.floor_char_boundary(at.saturating_sub(60));
        let to = body.ceil_char_boundary((at + 20).min(body.len()));
        wrong.push(format!(
            "run_bot can refuse at a step with no case: ...{}...",
            &body[from..to]
        ));
    }
    let mut names = std::collections::BTreeSet::new();
    named(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
        &mut names,
    );
    for name in names {
        if !CASES.iter().any(|c| c.name == name) && !NEVER.contains(&name.as_str()) {
            wrong.push(format!(
                "{name} is a setting with no case, and not listed as never refusing"
            ));
        }
    }
    wrong
}

fn file(path: &Path, content: &str, mode: u32) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

/// A home with the programs, a mail folder, the token in its default place, and what the database
/// cases need.
fn home() -> PathBuf {
    let d = std::env::temp_dir().join(format!("kureha-refusals-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    file(
        &d.join("bin/makiba"),
        "#!/bin/sh\necho '{\"interface\": 3, \"model\": {}}'\n",
        0o755,
    );
    file(&d.join("bin/claude"), "#!/bin/sh\n", 0o755);
    file(&d.join("bin/wrapper-value257"), "#!/bin/sh\n", 0o755);
    std::fs::create_dir_all(d.join("mail/cur")).unwrap();
    std::fs::create_dir_all(d.join("folder-value257")).unwrap();
    file(&d.join("plain-value257"), "", 0o600);
    file(&d.join(".config/kureha/discord-token"), "t\n", 0o600);
    d
}

type Vars = Vec<(String, String)>;

/// Settings with which the bot starts; the database is at its default place.
fn valid(d: &Path) -> Vars {
    [
        ("PATH", format!("{}:/usr/bin:/bin", d.join("bin").display())),
        ("KUREHA_PERSON_ID", "1".into()),
        (
            "KUREHA_MODEL",
            r#"["claude","-p","--tools","","--strict-mcp-config"]"#.into(),
        ),
        ("KUREHA_MONEY_CURRENCY", "USD".into()),
        ("KUREHA_MONEY_CAP_DAY", "1.00".into()),
        ("KUREHA_MONEY_CAP_MONTH", "20.00".into()),
        ("KUREHA_MODEL_NAME", "m1".into()),
        (
            "KUREHA_MODEL_PRICES",
            r#"{"m1":{"currency":"USD","per_call":"0.02"}}"#.into(),
        ),
        ("KUREHA_MAIL_DIR", d.join("mail").display().to_string()),
        ("KUREHA_MAIL_SELF", "me@example.com".into()),
    ]
    .map(|(n, v)| (n.to_string(), v))
    .to_vec()
}

/// `vars` with the fault of `case` over them.
fn faulty(d: &Path, mut vars: Vars, case: &Case) -> Vars {
    let folder = d.display().to_string();
    for (name, value) in case.with.iter().chain([&(case.name, case.value)]) {
        vars.retain(|(n, _)| n != name);
        vars.push((name.to_string(), value.replace("{d}", &folder)));
    }
    vars
}

/// `kureha doctor` with `service` as the settings file and `shell` as the shell's settings: what it
/// printed, and whether it exited zero.
fn doctor(d: &Path, service: &Vars, shell: &Vars) -> (String, bool) {
    let text: String = service
        .iter()
        .map(|(n, v)| format!("{n}='{v}'\n"))
        .collect();
    // The file is where each system's `doctor` looks with no unit and no LaunchAgent installed.
    file(&d.join(".config/kureha/env"), &text, 0o600);
    // A test fixture: it runs the built kureha binary, not product code (kureha#63).
    #[allow(clippy::disallowed_methods)]
    let out = Command::new(env!("CARGO_BIN_EXE_kureha"))
        .arg("doctor")
        .current_dir(d)
        .env_clear()
        .env("HOME", d)
        .envs(shell.iter().map(|(n, v)| (n, v)))
        .output()
        .unwrap();
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        out.status.success(),
    )
}

/// Whether this host can apply the model child's network bound; where `CI` is set, it must.
#[cfg(target_os = "linux")]
fn bound_applies(test: &str) -> bool {
    common::namespace_gate(test)
}

/// Whether this host can apply the model child's network bound; where `CI` is set, it must. On
/// macOS the bound takes a loopback listener, and `sandbox-exec` running `perl`: both are tried
/// here, not through the program's code.
#[cfg(not(target_os = "linux"))]
fn bound_applies(test: &str) -> bool {
    let listens = std::net::TcpListener::bind("127.0.0.1:0").is_ok();
    // A test fixture: the script does nothing and ends by itself.
    #[allow(clippy::disallowed_methods)]
    let sandboxes = Command::new("/usr/bin/sandbox-exec")
        .args(["-p", "(version 1)(allow default)", "--"])
        .args(["/usr/bin/perl", "-e", "1"])
        .status()
        .is_ok_and(|s| s.success());
    let applies = listens && sandboxes;
    assert!(
        applies || !common::ci_set(std::env::var_os("CI").as_deref()),
        "{test} cannot be left out in CI: listens {listens}, sandboxes {sandboxes}"
    );
    applies
}

#[test]
fn doctor_fails_for_every_setting_that_refuses_the_start() {
    let d = home();
    let mut wrong = uncovered();

    let (out, ok) = doctor(&d, &valid(&d), &valid(&d));
    assert!(out.contains("\nok   service: "), "{out}");
    if bound_applies("doctor_fails_for_every_setting_that_refuses_the_start") {
        assert!(ok, "{out}");
    }

    for case in CASES {
        let what = format!("{}={}", case.name, case.value);
        let (out, ok) = doctor(&d, &faulty(&d, valid(&d), case), &valid(&d));
        let named = out
            .lines()
            .any(|l| l.starts_with("FAIL service: ") && l.contains(case.name));
        if ok || !named {
            wrong.push(format!("the service's file with {what}:\n{out}"));
        } else if cfg!(target_os = "linux") && out.contains(case.secret) {
            wrong.push(format!("a value of the file is printed, {what}:\n{out}"));
        }
        // The shell's `HOME` is where the settings file is looked for.
        if case.name == "HOME" {
            continue;
        }
        let (out, ok) = doctor(&d, &valid(&d), &faulty(&d, valid(&d), case));
        let named = out.lines().any(|l| {
            l.starts_with("FAIL ") && !l.starts_with("FAIL service") && l.contains(case.name)
        });
        if ok || !named {
            wrong.push(format!("the shell with {what}:\n{out}"));
        }
    }
    let _ = std::fs::remove_dir_all(&d);
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
