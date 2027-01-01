//! `kureha doctor`: every check the bot needs to start, run in one pass, one line each.
//!
//! It never prints the token, never calls Discord and never runs the model (the model check is
//! only "the first word is an executable"). The database check opens (and so creates) the
//! database, as `kureha bot` would at start; the `service` line does so with a `KUREHA_DB` of the
//! settings file (kureha#256). The last three lines are what the bot starts without
//! and then calls no model or reads no mail (kureha#235); of a mail folder only the directories
//! are listed. One more line, `service`, checks what the service would have, which is not what
//! the shell has: on macOS the LaunchAgent (kureha#222), elsewhere the systemd user unit
//! (kureha#248). Where that line judged the settings, a line above it that lacks only what the
//! shell was not given warns and does not fail (kureha#251). makiba and mail are optional
//! (kureha#360): one that is not connected is `ok`, and the `makiba`, `mail` and `service` lines say
//! which are. After it, where `KUREHA_DESK_DIR` is
//! set, `desk folder` says whether the record knows that folder (kureha#341): `ok` is what the
//! person waits for before a key goes in, so it is a warning wherever that cannot be told. The last,
//! `last start`, is there only while the bot's last start ran no model (kureha#335), and fails.

use crate::model_tools::{self, Verdict};
use crate::port_probe::{self, Held};
use crate::{Error, bot, launchd, makiba, screen, service as systemd, store};
use bot::config::{self, PagePort};
use bot::desk_folder::Fault;
use bot::page::Page;
use bot::to_makiba as asking;
use bot::{awaited, desk, mail, money};
use jiff::Timestamp;
use std::borrow::Cow;
use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

/// The result of one check.
pub struct Check {
    pub what: &'static str,
    /// What was found (what is in place when it passed, what is wrong when it failed).
    pub found: String,
    /// What to do about it; `None` when the check passed.
    pub todo: Option<String>,
    /// The check passed but could not settle everything it looks at (the line says what).
    pub warn: bool,
    /// What the line says is wrong is only that this shell has no value for a setting
    /// (kureha#251).
    shell_lacks: bool,
}

impl Check {
    pub fn passed(&self) -> bool {
        self.todo.is_none()
    }

    /// `ok   <what>: <found>`, `WARN <what>: <found>` or `FAIL <what>: <found> -- <what to do>`.
    pub fn line(&self) -> String {
        let one = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
        match &self.todo {
            None if self.warn => format!("WARN {}: {}", self.what, one(&self.found)),
            None => format!("ok   {}: {}", self.what, one(&self.found)),
            Some(todo) => format!("FAIL {}: {} -- {}", self.what, one(&self.found), one(todo)),
        }
    }
}

fn pass(what: &'static str, found: impl Into<String>) -> Check {
    Check {
        what,
        found: found.into(),
        todo: None,
        warn: false,
        shell_lacks: false,
    }
}

fn fail(what: &'static str, found: impl Into<String>, todo: impl Into<String>) -> Check {
    Check {
        what,
        found: found.into(),
        todo: Some(todo.into()),
        warn: false,
        shell_lacks: false,
    }
}

/// `check`, marked as failing only for what this shell has no value for, when `shell_lacks`.
fn mark(mut check: Check, shell_lacks: bool) -> Check {
    check.shell_lacks = shell_lacks;
    check
}

/// Whether this process has no value for `name`.
fn unset(name: &str) -> bool {
    std::env::var_os(name).is_none_or(|v| v.is_empty())
}

/// The `service` line and what `run` needs to know of it.
struct Service {
    check: Check,
    /// The settings were judged, so this line says what the service lacks.
    judged: bool,
    /// The settings file's `KUREHA_MODEL_API_HOSTS`.
    hosts: Option<OsString>,
    /// The lines (`makiba`, `mail`) of the systems the service is connected to.
    connected: Vec<&'static str>,
    /// Its settings turn makiba off (kureha#411).
    turned_off: bool,
}

/// Runs every check, in a fixed order, whatever fails before.
pub fn run() -> Vec<Check> {
    let shell = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty());
    let mut checks = vec![person(), model(), token(), makiba(&shell), database()];
    checks.extend(week(&shell, Path::new(""), false));
    checks.extend(shell(config::PAGE_PORT).map(|raw| page_ports(&raw)));
    checks.extend(desk_folder(
        &shell,
        &std::env::current_dir().unwrap_or_default(),
    ));
    checks.extend(look_ups(&shell));
    checks.extend(requests(&shell));
    checks.extend(start_settings(
        &shell,
        std::env::var_os(TOKIO_WORKERS).as_deref(),
    ));
    let service = if cfg!(target_os = "macos") {
        Some(installed_service())
    } else {
        systemd_service()
    };
    if let Some(service) = service {
        if service.judged {
            // A shell that does not say so takes it as connected; what it then fails for is no
            // matter of the service.
            if service.turned_off && shell(makiba::SETTING).is_none() {
                let theirs = |c: &&mut Check| c.what == makiba::PROGRAM && !c.passed();
                checks
                    .iter_mut()
                    .filter(theirs)
                    .for_each(|c| c.shell_lacks = true);
            }
            yield_to_service(&mut checks, service.hosts, &service.connected);
        }
        checks.push(service.check);
    }
    #[cfg(target_os = "linux")]
    if let Err(e) = bot::isolate::landlock_ready() {
        for line in checks.iter_mut().filter(|c| c.what == "KUREHA_MODEL") {
            cannot_isolate_line(line, e.to_string());
        }
    }
    checks.extend(desk_known(&shell));
    checks.extend(last_start(&shell));
    checks
}

/// Where the `service` line decides, a shell line that lacks only what the shell was not given
/// becomes a warning that says so (kureha#251). A system not connected here is one only where the
/// service is `connected` to it (kureha#360).
fn yield_to_service(checks: &mut [Check], hosts: Option<OsString>, connected: &[&str]) {
    const SHELL: &str = "このシェルでの話で、サービスのことではありません（判定は service の行）：";
    for check in checks.iter_mut().filter(|c| c.shell_lacks) {
        if check.passed() && !connected.contains(&check.what) {
            continue;
        }
        // With no model command in the shell, its line never came to the network bound, which
        // the `service` line does not try (it reads only the form of the file's hosts).
        if check.what == "KUREHA_MODEL"
            && let Some(failed) = service_bound(hosts.clone())
        {
            *check = failed;
            continue;
        }
        check.found = match check.todo.take() {
            Some(todo) => format!("{SHELL}{}（{todo}）", check.found),
            None => format!("{SHELL}{}", check.found),
        };
        check.warn = true;
    }
}

/// The network bound of a model child with the settings file's hosts; a line only when it cannot
/// be applied. The line holds no value of the file.
fn service_bound(hosts: Option<OsString>) -> Option<Check> {
    const WHAT: &str = "KUREHA_MODEL";
    let from_file = hosts.is_some();
    let raw = hosts.map_or_else(
        || bot::config::DEFAULT_API_HOSTS.to_string(),
        |h| h.to_string_lossy().into_owned(),
    );
    // The error quotes the text it refuses: not repeated.
    let Ok(hosts) = bot::config::parse_api_hosts(&raw) else {
        return Some(fail(
            WHAT,
            "設定ファイルの KUREHA_MODEL_API_HOSTS が、カンマで区切ったホスト名として読めないため、kureha bot は起動しません",
            "英数字、ハイフン、ドットだけのホスト名を、カンマで区切って書いてください",
        ));
    };
    let error = bot::netns::Bound::for_bot(hosts).err()?;
    Some(fail(
        WHAT,
        if from_file {
            "設定ファイルの KUREHA_MODEL_API_HOSTS では、モデルの子プロセスのネットワークを絞れません"
                .to_string()
        } else {
            error.to_string()
        },
        BOUND_TODO,
    ))
}

/// What to do when the network bound cannot be applied.
const BOUND_TODO: &str = if cfg!(target_os = "linux") {
    "run kureha where unprivileged user namespaces are allowed (`unshare -rn true` must work)"
} else {
    "/usr/bin/sandbox-exec と /usr/bin/perl が使える Mac の、サンドボックスの外のターミナルで、もう一度 `kureha doctor` を実行してください"
};

/// What to do when the kernel cannot isolate the model child.
#[cfg(any(target_os = "linux", test))]
const LANDLOCK_TODO: &str = "Landlock ABI 3 以上の Linux（カーネル 6.2 以降）で kureha を動かしてください。カーネルが新しいのに使えないときは、起動時の設定 lsm= で Landlock が外されていないかを確かめてください";

/// The setting the bot's runtime reads for itself: one that is there and is no number from 1 to
/// [`MOST_WORKERS`] is refused.
const TOKIO_WORKERS: &str = "TOKIO_WORKER_THREADS";

/// A bound of kureha's own, far above any host's need: the runtime names none, and ends the start
/// with a count it cannot make room for.
const MOST_WORKERS: usize = 32767;

/// Whether the bot's own reader refuses what `var` gives.
type Refuses = fn(config::Var) -> bool;

/// The settings `run_bot` refuses to start for that no other line judges: their names, what to
/// write, and the bot's own reader (kureha#257). A reader's words are not repeated: some quote the
/// value.
const START_SETTINGS: &[(&str, &str, Refuses)] = &[
    ("KUREHA_DAILY_CAP", "整数", |v| {
        config::daily_cap_by(v).is_err()
    }),
    ("KUREHA_MAIL_DAILY_CAP", "整数", |v| {
        config::mail_daily_cap_by(v).is_err()
    }),
    (
        "KUREHA_UNREADABLE_MINUTES",
        "1以上の整数（分）",
        |v| config::unreadable_limit_by(v).is_err(),
    ),
    (
        "KUREHA_TIME_ZONE",
        "Asia/Tokyo のようなタイムゾーン名",
        |v| config::time_zone_by(v).is_err(),
    ),
    (
        "KUREHA_HISTORY_TURNS・KUREHA_HISTORY_CHARS",
        "整数",
        |v| config::history_limits_by(v).is_err(),
    ),
    (
        "KUREHA_DECISIONS_FOUND・KUREHA_DECISIONS_CHARS",
        "README にある範囲の整数",
        |v| config::decision_limits_by(v).is_err(),
    ),
    (
        "KUREHA_LIST_TIMES",
        "HH:MM をカンマで区切って",
        |v| config::list_times_by(v).is_err(),
    ),
    (
        "KUREHA_TIME_MORNING・KUREHA_TIME_NOON・KUREHA_TIME_EVENING・KUREHA_TIME_NIGHT",
        "HH:MM、この順に遅い時刻",
        |v| config::time_words_by(v).is_err(),
    ),
    ("KUREHA_NON_URGENT_CAP", "整数", |v| {
        config::non_urgent_cap_by(v).is_err()
    }),
    ("KUREHA_AWAITED_DAYS", "1以上の整数（日）", |v| {
        awaited::days_by(v).is_err()
    }),
    ("KUREHA_MAIL_MINUTES", "1以上の整数（分）", |v| {
        config::mail_interval_by(v).is_err()
    }),
    (
        "KUREHA_MAIL_WINDOW_DAYS",
        "1以上の整数（日）",
        |v| config::mail_window_by(v).is_err(),
    ),
    ("KUREHA_STALE_MINUTES", "1以上の整数（分）", |v| {
        config::stale_limit_by(v).is_err()
    }),
    (
        "KUREHA_MAIL_SILENT_HOURS",
        "1以上の整数（時間）",
        |v| config::mail_silent_limit_by(v).is_err(),
    ),
    ("KUREHA_BODY_DAYS", "1以上の整数（日）", |v| {
        bot::expire::days_by(v).is_err()
    }),
];

/// The settings of `get`, and the runtime's `workers` as it is set, for which the bot does not
/// start: each named with what to write, never with its value.
fn refused_at_start(
    get: &dyn Fn(&str) -> Option<OsString>,
    workers: Option<&OsStr>,
) -> Vec<String> {
    let mut refused: Vec<String> = START_SETTINGS
        .iter()
        .filter(|(_, _, refuses)| refuses(get))
        .map(|(names, what, _)| format!("{names}（{what}）"))
        .collect();
    let counts = |v: &OsStr| {
        let count = v.to_str().and_then(|v| v.parse::<usize>().ok());
        count.is_some_and(|n| (1..=MOST_WORKERS).contains(&n))
    };
    if workers.is_some_and(|v| !counts(v)) {
        refused.push(format!("{TOKIO_WORKERS}（1から{MOST_WORKERS}の整数）"));
    }
    refused
}

/// The `start settings` line, there only while the shell has a setting the bot does not start with.
fn start_settings(
    shell: &dyn Fn(&str) -> Option<OsString>,
    workers: Option<&OsStr>,
) -> Option<Check> {
    let refused = refused_at_start(shell, workers);
    (!refused.is_empty()).then(|| {
        fail(
            "start settings",
            format!(
                "この設定では kureha bot は起動しません：{}",
                refused.join("、")
            ),
            "書き直すか、消してください",
        )
    })
}

/// The `service` line for the systemd unit's settings file: none where there is neither that file
/// nor an installed unit.
fn systemd_service() -> Option<Service> {
    let env_file = systemd::env_file().ok()?;
    let installed = systemd::unit_file().is_ok_and(|unit| unit.exists());
    // A file that cannot be looked at is judged, and the line says why it cannot be read.
    if matches!(env_file.try_exists(), Ok(false)) && !installed {
        return None;
    }
    Some(judge(Manager::Systemd, std::env::var_os("HOME"), &env_file))
}

/// The `service` line for the settings file the installed LaunchAgent names, else the one
/// `kureha service install` would name.
fn installed_service() -> Service {
    let home = std::env::var_os("HOME");
    match launch_agent_env_file() {
        Ok(env_file) => judge(Manager::Launchd, home, &env_file),
        Err(e) => Service {
            check: fail("service", e.to_string(), "HOME を設定してください"),
            judged: true,
            hosts: None,
            connected: Vec::new(),
            turned_off: false,
        },
    }
}

/// The settings file of the service that runs: on macOS the one the installed LaunchAgent was
/// started with, elsewhere the one of the systemd unit.
pub fn service_env_file() -> Result<PathBuf, Error> {
    if cfg!(target_os = "macos") {
        launch_agent_env_file()
    } else {
        systemd::env_file()
    }
}

/// The settings file the installed LaunchAgent names, else the one `kureha service install` would
/// name.
fn launch_agent_env_file() -> Result<PathBuf, Error> {
    launchd::plist_file_in(std::env::var_os("HOME"))
        .ok()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|text| launchd::env_file_of_plist(&text))
        .map_or_else(systemd::env_file, Ok)
}

/// Who runs the service.
#[derive(Clone, Copy, PartialEq)]
enum Manager {
    Launchd,
    Systemd,
}

/// What the LaunchAgent would lack. It sees what launchd gives a LaunchAgent (`home`, a short
/// `PATH`) with the settings file's values over it, and nothing else of the shell's environment.
pub fn service(home: Option<OsString>, env_file: &Path) -> Check {
    judge(Manager::Launchd, home, env_file).check
}

/// The `service` line. The systemd one names settings and never a value of the file (kureha#248).
fn judge(manager: Manager, home: Option<OsString>, env_file: &Path) -> Service {
    const WHAT: &str = "service";
    let systemd_unit = manager == Manager::Systemd;
    let default_path = if systemd_unit {
        systemd::DEFAULT_PATH
    } else {
        launchd::DEFAULT_PATH
    };
    let file = match launchd::read_env_file(env_file) {
        Ok(vars) => vars,
        // systemd reads forms kureha does not (a continuation, a quoted value over lines): of
        // such a file nothing is judged, which is not the service lacking something.
        Err(e) if systemd_unit && std::fs::read(env_file).is_ok() => {
            return Service {
                check: Check {
                    what: WHAT,
                    found: format!("{e}。サービスに足りないものは判定していません"),
                    todo: None,
                    warn: true,
                    shell_lacks: false,
                },
                judged: false,
                hosts: None,
                connected: Vec::new(),
                turned_off: false,
            };
        }
        Err(e) => {
            return Service {
                check: fail(WHAT, e.to_string(), "設定ファイルを直してください"),
                judged: true,
                hosts: None,
                connected: Vec::new(),
                turned_off: false,
            };
        }
    };
    let get = |name: &str| -> Option<OsString> {
        match file.iter().rev().find(|(n, _)| n == name) {
            Some((_, v)) => Some(OsString::from(v)),
            None if name == "HOME" => home.clone(),
            None if name == "PATH" => Some(default_path.into()),
            None => None,
        }
        .filter(|v| !v.is_empty())
    };
    let mut lacks = Vec::new();
    if get("KUREHA_PERSON_ID").is_none_or(|v| v.to_string_lossy().trim().parse::<u64>().is_err()) {
        lacks.push("KUREHA_PERSON_ID（Discord のユーザー ID）".to_string());
    }
    // A LaunchAgent runs in `/` and a systemd user service in the home: a relative path is read
    // from there.
    let root = home
        .as_deref()
        .filter(|h| systemd_unit && !h.is_empty())
        .map_or(Path::new("/"), Path::new);
    let path = get("PATH").unwrap_or_default();
    let at = |p: PathBuf| find_executable(&root.join(p).to_string_lossy(), &path).is_some();
    let found = |word: &str| {
        if word.contains('/') {
            at(PathBuf::from(word))
        } else {
            std::env::split_paths(&path).any(|dir| at(root.join(dir).join(word)))
        }
    };
    let mut warnings = Vec::new();
    // Decided as the bot does at its start (kureha#360), with the service's record. Where only
    // that record could tell and it does not read, the line says that it cannot (kureha#413).
    let on_path = found(makiba::PROGRAM);
    let record = store::db_path_by(&get).map(|db| makiba::was_read_at(&root.join(db)));
    let was_read = matches!(record, Ok(Ok(true)));
    let why = makiba::connected(get(makiba::SETTING).as_deref(), was_read, on_path);
    let turned_off = makiba::is_off(get(makiba::SETTING).as_deref());
    let untold = why.is_none() && !turned_off && matches!(record, Ok(Err(_)));
    warnings.extend(makiba::warning(why, untold).map(str::to_string));
    if why.is_some() && !on_path {
        lacks.push("サービスの PATH にある makiba".to_string());
    }
    let argv = get("KUREHA_MODEL")
        .and_then(|v| serde_json::from_str::<Vec<String>>(&v.to_string_lossy()).ok())
        .filter(|argv| !argv.is_empty());
    // The bot's own refusal of a model command not read as tools-off (kureha#161), one read as
    // "cannot tell" included.
    match argv {
        None => lacks.push("KUREHA_MODEL（文字列の JSON 配列）".to_string()),
        Some(argv) => {
            if !found(&argv[0]) {
                lacks.push(if systemd_unit {
                    "サービスの PATH にあるモデルのコマンド（KUREHA_MODEL の最初の語）".to_string()
                } else {
                    format!("サービスの PATH にあるモデルのコマンド {}", argv[0])
                });
            }
            let declared: Vec<String> = get("KUREHA_MODEL_NO_TOOLS")
                .map(|v| {
                    v.to_string_lossy()
                        .split(',')
                        .map(|name| name.trim().to_string())
                        .filter(|name| !name.is_empty())
                        .collect()
                })
                .unwrap_or_default();
            if let Some(mut line) = model_tools::refusal(&argv, &declared) {
                // The bot's words quote the command.
                if systemd_unit {
                    line = format!(
                        "KUREHA_MODEL はツールが切ってあると読めないため、kureha bot を起動しません。{}",
                        if model_tools::is_claude(&argv) {
                            "--tools \"\" と --strict-mcp-config を付け、知っているフラグだけにしてください"
                        } else {
                            "ツールを持たないモデルなら、KUREHA_MODEL_NO_TOOLS に KUREHA_MODEL の最初の語を書いてください"
                        }
                    );
                }
                lacks.push(line);
            }
        }
    }
    let token = get("KUREHA_DISCORD_TOKEN_FILE")
        .map(PathBuf::from)
        .or_else(|| {
            get("XDG_CONFIG_HOME")
                .map(PathBuf::from)
                .or_else(|| get("HOME").map(|h| PathBuf::from(h).join(".config")))
                .map(|config| config.join("kureha/discord-token"))
        });
    // `read_token` errors never hold the token; the token itself is dropped here unprinted.
    if token
        .as_ref()
        .is_none_or(|p| bot::config::read_token(&root.join(p)).is_err())
    {
        lacks.push(match token {
            _ if systemd_unit => "本人だけが読める Discord のトークンファイル（KUREHA_DISCORD_TOKEN_FILE、未設定なら設定フォルダの kureha/discord-token）".to_string(),
            Some(p) => format!(
                "本人だけが読める Discord のトークンファイル {}（KUREHA_DISCORD_TOKEN_FILE）",
                p.display()
            ),
            None => "Discord のトークンファイル".to_string(),
        });
    }
    for check in week(&get, root, systemd_unit) {
        match check.todo {
            Some(todo) => lacks.push(format!("{}（{todo}）", check.found)),
            None if check.warn => warnings.push(check.found),
            None => {}
        }
    }
    // What the bot refuses at start, whatever the shell has (kureha#256). The network bound
    // itself is the host's matter, not the setting's, and is not tried here.
    let hosts = get("KUREHA_MODEL_API_HOSTS");
    if hosts
        .as_ref()
        .is_some_and(|h| bot::config::parse_api_hosts(&h.to_string_lossy()).is_err())
    {
        // The error quotes the text it refuses: not repeated.
        lacks.push(
            "カンマで区切ったホスト名として読める KUREHA_MODEL_API_HOSTS（英数字、ハイフン、ドットだけの名前）"
                .to_string(),
        );
    }
    // Where the service's pages would listen (kureha#261). A port that answers like a page of
    // kureha's is the running service's, as far as can be told: not something the service lacks.
    if let Some(raw) = get(config::PAGE_PORT) {
        match config::parse_page_port(&raw.to_string_lossy()) {
            PagePort::At(first) => {
                let ports: Vec<(Page, u16, Held)> = Page::ALL
                    .into_iter()
                    .map(|page| (page, page.port(first), held(page, page.port(first))))
                    .collect();
                // A holder that says nothing may be anything: a warning, as on `page ports`.
                if let Some(&(_, port, _)) = ports.iter().find(|p| p.2 == Held::Silent) {
                    warnings.push(if systemd_unit {
                        "画面のポート（KUREHA_PAGE_PORT から4つ）の1つが使われていますが、応答がないため、何が使っているか確かめられません".to_string()
                    } else {
                        format!(
                            "画面のポート {port} 番は使われていますが、応答がないため、何が使っているか確かめられません"
                        )
                    });
                }
                if let Some(&(page, port, _)) = ports.iter().find(|p| p.2 == Held::Other) {
                    lacks.push(if systemd_unit {
                        "空いている画面のポート（KUREHA_PAGE_PORT から4つ）".to_string()
                    } else {
                        format!(
                            "空いている画面のポート（{port} 番（{}）は、ほかのプログラムが使っています）",
                            page.name()
                        )
                    });
                }
            }
            _ => lacks.push("1024 から 49148 までの数字の KUREHA_PAGE_PORT".to_string()),
        }
    }
    // The outside program's folder (kureha#317), as the bot judges it at start. The words name it.
    match desk_folder(&get, root) {
        Some(Check {
            found,
            todo: Some(todo),
            ..
        }) => lacks.push(if systemd_unit {
            "KUREHA_DESK_DIR（調べもの係のフォルダ。/ から始まるパスで、実際にあるフォルダ）"
                .to_string()
        } else {
            format!("{found}（{todo}）")
        }),
        Some(check) if check.warn => warnings.push(check.found),
        _ => {}
    }
    // The limits of the look-ups (kureha#318), named without a value of the file on both systems.
    if let desk::Settings::Off { causes, .. } = desk::read(&get, Timestamp::now()) {
        lacks.push(format!("調べものの設定（{}）", desk::told(&causes, false)));
    }
    // Settings no line above names (kureha#257).
    let workers = file.iter().rev().find(|(n, _)| n == TOKIO_WORKERS);
    lacks.extend(refused_at_start(&get, workers.map(|(_, v)| OsStr::new(v))));
    // Only where the file has a say in the database's place: else the `database` line opens the
    // shell's (kureha#256).
    let places = ["KUREHA_DB", "XDG_STATE_HOME", "HOME"];
    if file.iter().any(|(n, _)| places.contains(&n.as_str())) {
        // The name as configured is judged before it is read from where the service runs.
        let opened = store::db_path_by(&get).and_then(|db| {
            systemd::plain_file(&db)?;
            let db = root.join(db);
            writable(&db).map_err(|e| Error::Command(format!("{}: {e}", db.display())))
        });
        if let Err(e) = opened {
            // The path and the error are the file's value.
            let words = "KUREHA_DB、XDG_STATE_HOME または HOME で決まるデータベース";
            lacks.push(if systemd_unit {
                format!(
                    "開いて書き込めるデータベース（{words}は開けません。KUREHA_DB に書き込めるファイルのパスを書いてください）"
                )
            } else {
                format!("開いて書き込めるデータベース（{words} {e}）")
            });
        }
    }
    // Requests for new work (kureha#378), as the bot judges them at its start.
    let asked = get(asking::SETTING);
    let judged = asking::judge(asked.as_deref(), why.is_some(), || {
        asking::waits_for_the_person(&[asking::WORD.into()], Some(&path))
    });
    if let Some(Err(off)) = judged {
        lacks.push(off.lacks().to_string());
    }
    // Which systems are connected, whatever else is found (kureha#360).
    let (makiba, mail) = (why.is_some(), get(mail::SETTING).is_some());
    let systems = [
        (makiba, "makiba", makiba::SETTING),
        (mail, "メール", mail::SETTING),
    ];
    // What cannot be told stands in neither list.
    let off: Vec<String> = systems
        .iter()
        .filter(|(on, _, setting)| !(*on || untold && *setting == makiba::SETTING))
        .map(|(_, name, setting)| format!("{name}（{setting}）"))
        .collect();
    let calendar = get(bot::calendar::SETTING).is_some();
    let mut ending = String::new();
    if !untold || mail || calendar {
        let names = bot::calendar::named(&makiba::names(makiba, mail), calendar);
        ending = format!("。{names}");
    }
    if !off.is_empty() {
        ending.push_str(&format!("。つないでいないもの：{}", off.join("、")));
    }
    // The shell's line of a system that may be connected is still a matter of the shell.
    let connected = [(makiba || untold, "makiba"), (mail, "mail")]
        .into_iter()
        .filter_map(|(on, line)| on.then_some(line))
        .collect();
    let check = if lacks.is_empty() && !warnings.is_empty() {
        Check {
            what: WHAT,
            found: format!("{}{ending}", warnings.join("、")),
            todo: None,
            warn: true,
            shell_lacks: false,
        }
    } else if lacks.is_empty() {
        pass(
            WHAT,
            format!(
                "{} の設定で、必要なものはそろっています{ending}",
                env_file.display()
            ),
        )
    } else {
        lacks.extend(warnings);
        fail(
            WHAT,
            format!("サービスに足りないもの：{}{ending}", lacks.join("、")),
            format!(
                "{} に書いてください（サービスはシェルの PATH を引き継ぎません）",
                env_file.display()
            ),
        )
    };
    Service {
        check,
        judged: true,
        hosts,
        connected,
        turned_off,
    }
}

fn held(page: Page, port: u16) -> Held {
    match bot::page::free(port) {
        Ok(()) => Held::Free,
        Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
            port_probe::ask(port, &page.refusal())
        }
        Err(_) => Held::Other,
    }
}

/// The `page ports` line, for a shell that sets `KUREHA_PAGE_PORT` (kureha#261).
fn page_ports(raw: &OsStr) -> Check {
    const WHAT: &str = "page ports";
    let PagePort::At(first) = config::parse_page_port(&raw.to_string_lossy()) else {
        return fail(
            WHAT,
            "KUREHA_PAGE_PORT を番号として使えません",
            "1024 から 49148 までの数字（ブラウザが使わせない番号を除く）を1つ書いてください（4つの画面がそこから順に4つの番号を使います）",
        );
    };
    let held: Vec<(Page, u16, Held)> = Page::ALL
        .into_iter()
        .map(|page| (page, page.port(first), held(page, page.port(first))))
        .collect();
    let range = format!("{first}〜{}", first + 3);
    if let Some((page, port, _)) = held.iter().find(|h| h.2 == Held::Other) {
        return fail(
            WHAT,
            format!(
                "{port} 番（{}）は、ほかのプログラムが使っています",
                page.name()
            ),
            "そのプログラムを止めるか、KUREHA_PAGE_PORT を別の番号にして kureha を再起動し、パソコン側の転送の番号も合わせてください",
        );
    }
    let warn = |found: String| Check {
        what: WHAT,
        found,
        todo: None,
        warn: true,
        shell_lacks: false,
    };
    if let Some((_, port, _)) = held.iter().find(|h| h.2 == Held::Silent) {
        return warn(format!(
            "{port} 番は使われていますが、応答がないため、何が使っているか確かめられません"
        ));
    }
    let answering: Vec<String> = held
        .iter()
        .filter(|h| h.2 == Held::Kureha)
        .map(|h| h.1.to_string())
        .collect();
    if !answering.is_empty() {
        let which = if answering.len() == held.len() {
            range
        } else {
            answering.join("、")
        };
        return warn(format!(
            "{which} 番は、kureha の画面と同じ応答を返しています。いま動いているこの kureha かどうかは確かめられません。この kureha を動かしていないのにこう出るときは、別の kureha が使っています。KUREHA_PAGE_PORT を別の番号にしてください"
        ));
    }
    pass(
        WHAT,
        format!("画面は 127.0.0.1 の {range} 番で開きます。どの番号も空いています"),
    )
}

/// The `KUREHA_DESK_DIR` line, where `get` gives that setting or `KUREHA_DESK` (kureha#317). It
/// looks at no file in the folder and starts no child: the bot tries at each start that a model
/// child cannot read it.
fn desk_folder(get: &dyn Fn(&str) -> Option<OsString>, root: &Path) -> Option<Check> {
    const WHAT: &str = "KUREHA_DESK_DIR";
    match bot::desk_folder::judged(get, root) {
        Ok(None) => None,
        Ok(Some(true)) => Some(pass(
            WHAT,
            "モデルの子プロセスに読ませないフォルダです。読めないことは kureha bot の起動のたびに試します",
        )),
        Ok(Some(false)) => Some(Check {
            what: WHAT,
            found: "KUREHA_DESK_DIR のフォルダはまだありません。できたときから、モデルの子プロセスには読ませません".to_string(),
            todo: None,
            warn: true,
            shell_lacks: false,
        }),
        Err(fault) => {
            let (found, todo) = fault.told();
            Some(mark(fail(WHAT, found, todo), fault == Fault::Unset))
        }
    }
}

/// The `look-ups` line, where `get` gives `KUREHA_DESK` (kureha#318): whether that command and the
/// seven limits read and fit each other. It runs nothing and repeats no value that does not read.
fn look_ups(get: &dyn Fn(&str) -> Option<OsString>) -> Option<Check> {
    const WHAT: &str = "look-ups";
    match desk::read(get, Timestamp::now()) {
        desk::Settings::Unset => None,
        desk::Settings::On { .. } => Some(pass(WHAT, "調べもののコマンドと上限の設定は読めます")),
        desk::Settings::Off { causes, .. } => {
            let only_unset = causes.iter().all(|c| c.why == desk::Wrong::Unset);
            Some(mark(
                fail(
                    WHAT,
                    format!(
                        "この設定では調べものを使えません（ほかの機能はそのまま動きます）：{}",
                        desk::told(&causes, true)
                    ),
                    "直して kureha を再起動してください。調べものを使わないなら KUREHA_DESK を消してください",
                ),
                only_unset,
            ))
        }
    }
}

/// The `requests` line, where `get` gives the setting that turns them on (kureha#378). It runs the
/// receiver's help, never the command itself.
fn requests(get: &dyn Fn(&str) -> Option<OsString>) -> Option<Check> {
    const WHAT: &str = "requests";
    let value = get(asking::SETTING);
    let judged = asking::judge(value.as_deref(), connects(get).is_some(), || {
        asking::waits_for_the_person(&[asking::WORD.into()], None)
    })?;
    Some(match judged {
        Ok(most) => pass(WHAT, asking::on_words(most)),
        Err(off) => {
            let (found, todo) = off.told();
            fail(WHAT, found, todo)
        }
    })
}

// The `desk folder` lines (kureha#341), in the person's language. They hold no path and no other
// value of a setting (kureha#248).
const DESK_KNOWN: &str = "{who}の設定のフォルダは記録済みです（照合番号 {code}）。次の起動からは、設定を消しても、モデルの子プロセスに読ませません。記録より前から動いている kureha bot やモデルの子プロセスには効かないため、このあとまだコンピュータを再起動していなければ、鍵を置く前に再起動してください";
const DESK_NOT_KNOWN: &str = "{who}の設定のフォルダは、まだ記録にありません（または確かめられません）。kureha bot を一度起動してから、もう一度 kureha doctor を実行し、ok になるまでそこに鍵を置かないでください";
const DESK_CANNOT_TELL: &str = "{who}の設定のフォルダが記録にあるか、確かめられません：{why}。もう一度 kureha doctor を実行し、ok になるまでそこに鍵を置かないでください";
const DESK_NO_DB: &str = "サービスの設定ファイルに、/ から始まるパスの KUREHA_DB がないため、サービスがどの記録を使うか分かりません。いま使っている記録のパスを KUREHA_DB に書いてください";
const DESK_TWICE: &str = "サービスの設定ファイルに、KUREHA_DESK_DIR か KUREHA_DB の行が 2 行以上あります。サービスは最後の行だけを使うため、別のフォルダのことかもしれません。正しい 1 行だけを残し、kureha を再起動してください";
const DESK_NOT_AS_WRITTEN: &str = "サービスの設定ファイルの {name} の行は、書いてあるとおりには読まれないか、制御文字（タブなど）が入っています。打ったのとは別のフォルダや記録のことかもしれません。鍵を置いてあれば、読まれたものとして先に取り出してください。そのうえで README の「The outside program's folder」の手順 2 のとおりに直し、手順 2〜6 をやり直して、新しい鍵を置いてください";
const DESK_OTHER_SERVICE: &str = "入っているサービスの定義が、この kureha がこの設定ファイルのために書くものと違うか、ありません。`kureha service install` を実行し、出てくる行も実行してください";
const DESK_DROP_IN: &str = "サービスの定義に変更（kureha.service.d や service.d のファイル、別の場所の kureha.service、kureha.service の別名、SYSTEMD_UNIT_PATH）が足されているか、それを確かめられないため、サービスの設定が分かりません。`systemctl --user cat kureha` で中身を見て、足された変更のファイルを外し、`systemctl --user daemon-reload` を実行して kureha を再起動してください";

/// The `desk folder` lines: whether the next start knows the folder of `KUREHA_DESK_DIR` by the
/// record, for the service's settings and for the shell's, each where it names one. One line when
/// both name the same folder and record and come out the same. This look makes and changes nothing.
fn desk_known(shell: &dyn Fn(&str) -> Option<OsString>) -> Vec<Check> {
    let here = std::env::current_dir().unwrap_or_default();
    let of_shell = bot::desk_folder::seen(shell, &here).map(|seen| (seen, Vec::new()));
    let line = |who: &str, code: &Option<String>, why: &[Cow<'static, str>]| {
        let found = match code {
            Some(code) if why.is_empty() => DESK_KNOWN.replace("{code}", code),
            _ if why.is_empty() => DESK_NOT_KNOWN.to_string(),
            _ => DESK_CANNOT_TELL.replace(
                "{why}",
                &why.iter()
                    .map(AsRef::as_ref)
                    .collect::<Vec<&str>>()
                    .join("。"),
            ),
        };
        Check {
            what: "desk folder",
            found: found.replace("{who}", who),
            todo: None,
            warn: code.is_none() || !why.is_empty(),
            shell_lacks: false,
        }
    };
    match (desk_of_service(), of_shell) {
        (Some(service), Some(shell)) if service == shell => {
            vec![line("サービスとこのシェル", &service.0.code, &service.1)]
        }
        (service, shell) => [("サービス", service), ("このシェル", shell)]
            .into_iter()
            .filter_map(|(who, seen)| seen.map(|(seen, why)| line(who, &seen.code, &why)))
            .collect(),
    }
}

// The `last start` line (kureha#335), with the reason's own words. No path either.
const NO_MODEL: &str = "{who}の記録では、最後に起動できたとき、モデルを動かしていません。{found}";
const NO_MODEL_TODO: &str = "{key}{todo}。直したら kureha を再起動してください。この行は、モデルを使える起動があるまで FAIL のままです";

/// The `last start` lines: there only while the last start ran no model, by the record of the
/// service's settings file and by the shell's, once when both are one record. The settings as they
/// are now are the other lines' to judge. This look makes and changes nothing.
fn last_start(shell: &dyn Fn(&str) -> Option<OsString>) -> Vec<Check> {
    let real = |root: &Path, get: &dyn Fn(&str) -> Option<OsString>| {
        let db = root.join(store::db_path_by(get).ok()?);
        db.canonicalize().ok()
    };
    let here = std::env::current_dir().unwrap_or_default();
    let of_shell = real(&here, shell);
    let home = std::env::var_os("HOME");
    let of_service = service_lines().and_then(|vars| {
        let get = |name: &str| -> Option<OsString> {
            match vars.iter().rev().find(|l| l.name == name) {
                Some(l) => Some(OsString::from(&l.value)),
                None if name == "HOME" => home.clone(),
                None => None,
            }
            .filter(|v| !v.is_empty())
        };
        // Where the service runs, which a relative path is read from.
        let root = home.as_deref().filter(|_| !cfg!(target_os = "macos"));
        real(root.map_or(Path::new("/"), Path::new), &get)
    });
    let records = if of_service.is_some() && of_service == of_shell {
        vec![("サービスとこのシェル", of_shell)]
    } else {
        vec![("サービス", of_service), ("このシェル", of_shell)]
    };
    let line = |(who, db): (&str, Option<PathBuf>)| {
        let why = no_model_at_last(&db?)?;
        let todo = NO_MODEL_TODO
            .replace("{key}", why.key().unwrap_or_default())
            .replace("{todo}", why.todo());
        let found = NO_MODEL.replace("{who}", who);
        Some(fail(
            "last start",
            found.replace("{found}", why.found()),
            todo,
        ))
    };
    records.into_iter().filter_map(line).collect()
}

/// The lines of the settings file the `service` line judges: the one the service that runs was
/// started with.
fn service_lines() -> Option<Vec<launchd::Line>> {
    launchd::read_env_lines(&service_env_file().ok()?).ok()
}

/// Why the last start on the record `db` ran no model. A record that does not read is the
/// `database` line's to tell.
fn no_model_at_last(db: &Path) -> Option<bot::no_model::Why> {
    let flags = rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY;
    let conn = rusqlite::Connection::open_with_flags(db, flags).ok()?;
    bot::no_model::last(&conn).ok()?
}

/// The service as it is installed, beside the one this kureha writes for its settings file.
struct Installed {
    /// The settings file `kureha service install` would name, never the one the installed service
    /// names: that one would be compared with itself.
    env_file: PathBuf,
    /// Something stands where the service's definition does.
    there: bool,
    text: Option<String>,
    /// What systemd adds to the unit or takes in its place, from any folder it reads units from.
    changed: bool,
}

impl Installed {
    fn found() -> Result<Installed, Error> {
        let mac = cfg!(target_os = "macos");
        let env_file = systemd::env_file()?;
        let place = match mac {
            true => launchd::plist_file_in(std::env::var_os("HOME"))?,
            false => systemd::unit_file()?,
        };
        Ok(Installed {
            env_file,
            there: stands(&place),
            text: std::fs::read_to_string(&place).ok(),
            changed: !mac && systemd::changed(&place, &|name| std::env::var_os(name)),
        })
    }

    /// Whether it is the definition this kureha writes.
    fn as_written(&self) -> bool {
        let Ok(exe) = std::env::current_exe() else {
            return false;
        };
        let written = match cfg!(target_os = "macos") {
            true => launchd::plist_text(&exe, &self.env_file).ok(),
            false => Some(systemd::unit_text(&exe, &self.env_file)),
        };
        self.text.is_some() && self.text == written
    }
}

/// Whether something is at `path`, a link that leads nowhere too, or that cannot be told.
fn stands(path: &Path) -> bool {
    !std::fs::symlink_metadata(path).is_err_and(|e| {
        matches!(
            e.kind(),
            std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
        )
    })
}

/// What the service runs with, for a command that must know it for sure (kureha#342).
pub(crate) enum OfService {
    /// There is neither a service nor a settings file for one.
    Nothing,
    /// It cannot be told: why, in the person's language.
    Untold(String),
    Told(Gets),
}

/// The settings a service gets.
pub(crate) struct Gets {
    vars: Vec<(String, String)>,
    home: Option<OsString>,
    /// Where the service runs, which a relative path is read from.
    pub(crate) root: PathBuf,
}

impl Gets {
    #[cfg(test)]
    pub(crate) fn of(vars: &[(&str, &Path)]) -> Gets {
        let text = |(name, value): &(&str, &Path)| (name.to_string(), value.display().to_string());
        Gets {
            vars: vars.iter().map(text).collect(),
            home: None,
            root: "/".into(),
        }
    }

    /// One set to nothing is not given.
    pub(crate) fn get(&self, name: &str) -> Option<OsString> {
        match self.vars.iter().rev().find(|(n, _)| n == name) {
            Some((_, value)) => Some(OsString::from(value)),
            None if name == "HOME" => self.home.clone(),
            None => None,
        }
        .filter(|v| !v.is_empty())
    }
}

/// The settings of the service, whichever they are. A settings file with no service counts: one may
/// be installed for it.
pub(crate) fn of_service() -> OfService {
    let installed = match Installed::found() {
        Ok(installed) => installed,
        Err(e) => return OfService::Untold(e.to_string()),
    };
    if installed.changed {
        return OfService::Untold(DESK_DROP_IN.into());
    }
    if installed.there && !installed.as_written() {
        return OfService::Untold(DESK_OTHER_SERVICE.into());
    }
    if !installed.there && !stands(&installed.env_file) {
        return OfService::Nothing;
    }
    let home = std::env::var_os("HOME").filter(|home| !home.is_empty());
    match launchd::read_env_file(&installed.env_file) {
        Ok(vars) => OfService::Told(Gets {
            vars,
            root: match &home {
                Some(home) if !cfg!(target_os = "macos") => home.into(),
                _ => "/".into(),
            },
            home,
        }),
        Err(e) => OfService::Untold(e.to_string()),
    }
}

/// The folder of the service's settings file, with why its record cannot be told. When only the
/// installed LaunchAgent's file names a folder, that one, which is never `ok`.
fn desk_of_service() -> Option<(bot::desk_folder::Seen, Vec<Cow<'static, str>>)> {
    let home = std::env::var_os("HOME");
    let installed = Installed::found().ok()?;
    // As the service would see it; a relative path is refused below or is no folder's.
    let seen_in = |file: &Path| {
        let vars = launchd::read_env_lines(file).ok()?;
        // The service takes the last line of a name.
        let last = |name: &str| vars.iter().rev().find(|l| l.name == name);
        let get = |name: &str| -> Option<OsString> {
            match last(name) {
                Some(l) => Some(OsString::from(&l.value)),
                None if name == "HOME" => home.clone(),
                None => None,
            }
            .filter(|v| !v.is_empty())
        };
        let mut why: Vec<Cow<'static, str>> = Vec::new();
        // The person may have meant another line than the last.
        let twice = |name: &str| vars.iter().filter(|l| l.name == name).count() > 1;
        if twice("KUREHA_DESK_DIR") || twice("KUREHA_DB") {
            why.push(DESK_TWICE.into());
        }
        if !get("KUREHA_DB").is_some_and(|db| Path::new(&db).is_absolute()) {
            why.push(DESK_NO_DB.into());
        }
        // Or another folder or record than the one typed (kureha#350).
        let odd: Vec<&str> = ["KUREHA_DESK_DIR", "KUREHA_DB"]
            .into_iter()
            .filter(|name| {
                last(name).is_some_and(|l| !l.as_written || l.value.contains(char::is_control))
            })
            .collect();
        if !odd.is_empty() {
            why.push(
                DESK_NOT_AS_WRITTEN
                    .replace("{name}", &odd.join(" と "))
                    .into(),
            );
        }
        Some((bot::desk_folder::seen(&get, Path::new("/"))?, why))
    };
    let other = || {
        let named = installed.text.as_deref();
        let named = named.filter(|_| cfg!(target_os = "macos"))?;
        seen_in(&launchd::env_file_of_plist(named)?)
    };
    let (seen, mut why) = seen_in(&installed.env_file).or_else(other)?;
    if !installed.as_written() {
        why.push(DESK_OTHER_SERVICE.into());
    }
    if installed.changed {
        why.push(DESK_DROP_IN.into());
    }
    Some((seen, why))
}

fn person() -> Check {
    const WHAT: &str = "KUREHA_PERSON_ID";
    match bot::config::person_id() {
        Ok(_) => pass(WHAT, "set"),
        Err(e) => mark(
            fail(
                WHAT,
                e.to_string(),
                "set it to the person's numeric Discord user id",
            ),
            unset(WHAT),
        ),
    }
}

/// Makes `line`, the `KUREHA_MODEL` one, say that the kernel cannot isolate the model child, for
/// `why`: a failure whatever the settings are, since none of this shell or of the service makes up
/// for it (kureha#459). What else the line failed for stays. It is the last word on the line, after
/// the `service` line has had its say on it.
#[cfg(any(target_os = "linux", test))]
fn cannot_isolate_line(line: &mut Check, why: String) {
    let (found, todo) = match line.todo.take() {
        Some(todo) => (
            format!("{why}ほかに：{}", line.found),
            format!("{LANDLOCK_TODO}。ほかに：{todo}"),
        ),
        None => (why, LANDLOCK_TODO.to_string()),
    };
    *line = fail(line.what, found, todo);
}

fn model() -> Check {
    const WHAT: &str = "KUREHA_MODEL";
    let argv = match bot::config::model_argv() {
        Ok(a) => a,
        Err(e) => {
            return mark(
                fail(
                    WHAT,
                    e.to_string(),
                    "set it to a JSON array of strings, the model command",
                ),
                unset(WHAT),
            );
        }
    };
    let shell_path = std::env::var_os("PATH").unwrap_or_default();
    let Some(p) = find_executable(&argv[0], &shell_path) else {
        return fail(
            WHAT,
            format!("{} is not an executable", argv[0]),
            "put the first word on PATH or give its full path",
        );
    };
    // The model child's network bound (kureha#155): the same proof `kureha bot` runs at start.
    let hosts = match bot::config::model_api_hosts() {
        Ok(h) => h,
        Err(e) => {
            return fail(
                WHAT,
                e.to_string(),
                "set KUREHA_MODEL_API_HOSTS to host names separated by commas",
            );
        }
    };
    let bound = match bot::netns::Bound::for_bot(hosts) {
        Ok(bound) => bound,
        Err(e) => {
            return fail(WHAT, e.to_string(), BOUND_TODO);
        }
    };
    let found = format!(
        "{} is executable; its network goes only to {}",
        p.display(),
        bound.hosts().join(", ")
    );
    // Whether the child runs with web fetch, web search and shell tools off (kureha#156): read
    // from the argument list only; the model is not run.
    match model_tools::classify_with(&argv, &bot::config::model_no_tools()) {
        Verdict::Declared { program } => pass(
            WHAT,
            format!(
                "{found}。{program} は KUREHA_MODEL_NO_TOOLS に、ツールを持たないモデルとして宣言されています（kureha は確かめません）"
            ),
        ),
        Verdict::Off { setting } => pass(
            WHAT,
            format!(
                "{found}。モデルの子プロセスのWeb取得・Web検索・シェルのツールは切ってあります({setting})"
            ),
        ),
        Verdict::On { why } => fail(
            WHAT,
            format!(
                "{found}。モデルの子プロセスのWeb取得・Web検索・シェルのツールが切ってありません({why})"
            ),
            "KUREHA_MODEL に --tools \"\" と --strict-mcp-config を足してください",
        ),
        Verdict::CannotTell { why } => fail(
            WHAT,
            format!(
                "{found}。ツールが切ってあるか判定できません。切ってある、とは言えません({why})"
            ),
            if model_tools::is_claude(&argv) {
                "このままでは kureha bot は起動しません（KUREHA_MODEL_NO_TOOLS は claude には使えません）".to_string()
            } else {
                format!(
                    "このままでは kureha bot は起動しません。ツールを持たないモデルなら、KUREHA_MODEL_NO_TOOLS に {} と書いてください",
                    argv[0]
                )
            },
        ),
    }
}

fn token() -> Check {
    const WHAT: &str = "Discord token file";
    let path = match bot::config::token_path() {
        Ok(p) => p,
        Err(e) => {
            return fail(WHAT, e.to_string(), "set KUREHA_DISCORD_TOKEN_FILE or HOME");
        }
    };
    // `read_token` errors never hold the token; the token itself is dropped here unprinted.
    match bot::config::read_token(&path) {
        Ok(_) => pass(WHAT, format!("{} is private and not empty", path.display())),
        Err(e) => mark(
            fail(
                WHAT,
                e.to_string(),
                format!(
                    "put the bot token in {} and chmod 600 it (the place is KUREHA_DISCORD_TOKEN_FILE's)",
                    path.display()
                ),
            ),
            // Nothing at the default place, and the shell names no other.
            unset("KUREHA_DISCORD_TOKEN_FILE") && matches!(path.try_exists(), Ok(false)),
        ),
    }
}

/// Why makiba is connected, as the bot decides it with the settings and the record of `get`.
fn connects(get: &dyn Fn(&str) -> Option<OsString>) -> Option<makiba::Why> {
    // A record that does not read says nothing of makiba here: the `database` line fails for it.
    let was_read = store::db_path_by(get)
        .and_then(|db| makiba::was_read_at(&db))
        .unwrap_or(false);
    let on_path = find_executable(makiba::PROGRAM, &get("PATH").unwrap_or_default()).is_some();
    makiba::connected(get(makiba::SETTING).as_deref(), was_read, on_path)
}

/// Whether makiba is connected, as the bot decides it with this shell's settings and record, and
/// then whether it can be read (kureha#360).
fn makiba(get: &dyn Fn(&str) -> Option<OsString>) -> Check {
    const WHAT: &str = "makiba";
    let Some(why) = connects(get) else {
        let found = makiba::not_connected(get(makiba::SETTING).as_deref());
        return mark(pass(WHAT, found), true);
    };
    let unreadable = |e: Error, todo: String| {
        let why = why.words();
        fail(
            WHAT,
            format!("つないでいますが、読めません（{why}）：{e}"),
            todo,
        )
    };
    let read = format!("読めました（interface {}）", screen::INTERFACE);
    match screen::read_from_makiba().map(|text| screen::read(&text)) {
        Err(e) => unreadable(e, "makiba を入れて PATH に置いてください".to_string()),
        Ok(Err(e)) => unreadable(
            e,
            format!(
                "interface {} の画面を出す makiba を使ってください",
                screen::INTERFACE
            ),
        ),
        Ok(Ok(_)) if why == makiba::Why::Wrong => Check {
            what: WHAT,
            found: format!("{}。画面は{read}", makiba::WRONG),
            todo: None,
            warn: true,
            shell_lacks: false,
        },
        Ok(Ok(_)) => pass(
            WHAT,
            format!("つないでいます（{}）。画面を{read}", why.words()),
        ),
    }
}

fn database() -> Check {
    const WHAT: &str = "database";
    let path = match store::db_path() {
        Ok(p) => p,
        Err(e) => {
            return fail(WHAT, e.to_string(), "set KUREHA_DB, XDG_STATE_HOME or HOME");
        }
    };
    match systemd::plain_file(&path).and_then(|()| writable(&path)) {
        Ok(()) => pass(WHAT, format!("{} is writable", path.display())),
        Err(e) => fail(
            WHAT,
            format!("{}: {e}", path.display()),
            "make its folder writable, or set KUREHA_DB to a writable path (the place comes from KUREHA_DB, XDG_STATE_HOME or HOME)",
        ),
    }
}

/// Opens (and so creates) the database at `path`, as `kureha bot` would, and writes to it.
fn writable(path: &Path) -> Result<(), Error> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut conn = store::open(path)?;
    // A real write (it needs the journal file too): set `user_version` to its own value.
    let tx = conn.transaction()?;
    let version: i64 = tx.pragma_query_value(None, "user_version", |r| r.get(0))?;
    tx.pragma_update(None, "user_version", version)?;
    tx.commit()?;
    Ok(())
}

/// The settings without which the bot starts and then calls no model or reads no mail, as `get`
/// gives them; a relative mail folder is read from `root` (kureha#235). With `bare` the words
/// name settings and hold no value of one (kureha#248).
fn week(get: &dyn Fn(&str) -> Option<OsString>, root: &Path, bare: bool) -> [Check; 3] {
    [
        money_settings(get, bare),
        model_env(get, bare),
        mail_settings(get, root, bare),
    ]
}

fn money_settings(get: &dyn Fn(&str) -> Option<OsString>, bare: bool) -> Check {
    const WHAT: &str = "money settings";
    let lacks = money::lacks(get);
    if lacks.is_empty() {
        return pass(
            WHAT,
            "the caps, the model's name and its price are set".to_string(),
        );
    }
    let (what, write): (Vec<&str>, Vec<&str>) = lacks
        .iter()
        .map(|l| {
            if bare {
                (l.bare_what.as_str(), l.bare_write.as_str())
            } else {
                (l.what.as_str(), l.write.as_str())
            }
        })
        .unzip();
    mark(
        fail(
            WHAT,
            format!(
                "このままではモデルは一度も呼ばれません：{}",
                what.join("、")
            ),
            format!("次のように書いてください：{}", write.join("、")),
        ),
        lacks.iter().all(|l| l.unset),
    )
}

fn model_env(get: &dyn Fn(&str) -> Option<OsString>, bare: bool) -> Check {
    const WHAT: &str = "KUREHA_MODEL_ENV";
    let raw = get(WHAT).unwrap_or_default();
    // The bot's own refusal repeats the word it could not read, which may be a value pasted in
    // place of a name: not repeated here.
    let Ok(names) = bot::config::parse_model_env(&raw.to_string_lossy()) else {
        return fail(
            WHAT,
            "KUREHA_MODEL_ENV に、渡せる環境変数の名前として読めないものがあるので、kureha bot は起動しません",
            "値ではなく名前だけを、カンマで区切って書いてください（HOME など kureha が決める変数は書けません）",
        );
    };
    let unset: Vec<&str> = names
        .iter()
        .filter(|name| get(name).is_none())
        .map(String::as_str)
        .collect();
    if unset.is_empty() {
        return pass(WHAT, "every variable it names is set");
    }
    // The names are what the file holds as `KUREHA_MODEL_ENV`'s value.
    if bare {
        return fail(
            WHAT,
            "KUREHA_MODEL_ENV が名指しする変数に、設定されていないものがあります",
            "名指しした変数をそれぞれ書くか、KUREHA_MODEL_ENV から外してください",
        );
    }
    let unset = unset.join("、");
    mark(
        fail(
            WHAT,
            format!("KUREHA_MODEL_ENV が名指しする {unset} が設定されていません"),
            format!("{unset} を設定するか、KUREHA_MODEL_ENV から外してください"),
        ),
        true,
    )
}

fn mail_settings(get: &dyn Fn(&str) -> Option<OsString>, root: &Path, bare: bool) -> Check {
    const WHAT: &str = "mail";
    let Some(setting) = get(mail::SETTING) else {
        // Not connected is no fault (kureha#360).
        let found = format!(
            "つないでいません。つなぐには、{} に Maildir のフォルダを、{} にご自分のアドレスを書いてください",
            mail::SETTING,
            awaited::SELF_SETTING
        );
        return mark(pass(WHAT, found), true);
    };
    let mut wrong = Vec::new();
    let mut todo = Vec::new();
    for folder in mail::folders(Path::new(&setting)) {
        if let Err(e) = mail::readable(&root.join(folder)) {
            // The error names the folder.
            wrong.push(if bare {
                format!("{} のメールフォルダを読めません", mail::SETTING)
            } else {
                e.to_string()
            });
        }
    }
    if !wrong.is_empty() {
        todo.push(format!(
            "{} には、cur か new がある読めるフォルダを書いてください",
            mail::SETTING
        ));
    }
    // A folder no rule can refuse to the model: the bot would run without one (kureha#441).
    for fault in bot::desk_folder::fetched_faults(get, root) {
        let (found, repair) = fault.told();
        wrong.push(if bare {
            format!(
                "{} のフォルダに、モデルの子プロセスから守れないものがあり、kureha はモデルなしで動きます",
                mail::SETTING
            )
        } else {
            found
        });
        todo.push(repair);
    }
    // Only an address that was never given, with folders that read, is the shell's lack.
    let only_own_unset = wrong.is_empty() && get(awaited::SELF_SETTING).is_none();
    let own = get(awaited::SELF_SETTING).unwrap_or_default();
    if awaited::addresses(&own.to_string_lossy()).is_empty() {
        wrong.push(format!(
            "{} がないので、返信が必要かは判断されず、返事待ちも出ません",
            awaited::SELF_SETTING
        ));
        todo.push(format!(
            "{} にご自分のアドレスを（いくつもあればカンマで区切って）書いてください",
            awaited::SELF_SETTING
        ));
    }
    if wrong.is_empty() {
        return pass(
            WHAT,
            "つないでいます。メールフォルダを読めて、ご自分のアドレスもあります",
        );
    }
    mark(
        fail(WHAT, wrong.join("、"), todo.join("、")),
        only_own_unset,
    )
}

/// The file `word` names as a program: a path with a slash as it is, a bare name on `path`.
pub(crate) fn find_executable(word: &str, path: &OsStr) -> Option<PathBuf> {
    let is_exec = |p: &Path| {
        let Ok(c) = std::ffi::CString::new(p.as_os_str().as_bytes()) else {
            return false;
        };
        std::fs::metadata(p).is_ok_and(|m| m.is_file())
            // SAFETY: `c` is a valid NUL-terminated path for the call.
            && unsafe { libc::access(c.as_ptr(), libc::X_OK) } == 0
    };
    if word.contains('/') {
        let p = PathBuf::from(word);
        return is_exec(&p).then_some(p);
    }
    std::env::split_paths(path)
        .map(|d| d.join(word))
        .find(|p| is_exec(p))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_worker_count_the_runtime_is_not_to_be_given_is_refused() {
        for (value, refused) in [
            ("1", false),
            ("32767", false),
            ("32768", true),
            ("18446744073709551615", true),
            ("0", true),
            ("", true),
        ] {
            let got = refused_at_start(&|_| None, Some(OsStr::new(value)));
            assert_eq!(!got.is_empty(), refused, "{value:?}: {got:?}");
        }
    }

    #[test]
    fn the_line_of_a_kernel_that_cannot_isolate_keeps_what_else_is_wrong() {
        const WHY: &str = "隔離できません。";
        let missing = || fail("KUREHA_MODEL", "x is not an executable", "put x on PATH");

        let mut check = missing();
        cannot_isolate_line(&mut check, WHY.to_string());
        let line = check.line();
        assert!(line.starts_with("FAIL KUREHA_MODEL: 隔離"), "{line}");
        assert!(line.contains("x is not an executable"), "{line}");
        assert!(line.contains("put x on PATH"), "{line}");

        // A line that passed, or that the `service` line turned into a warning, adds nothing.
        let mut warned = pass("KUREHA_MODEL", "only this shell");
        warned.warn = true;
        for mut check in [pass("KUREHA_MODEL", "x is executable"), warned] {
            cannot_isolate_line(&mut check, WHY.to_string());
            assert_eq!(
                check.line(),
                format!("FAIL KUREHA_MODEL: {WHY} -- {LANDLOCK_TODO}")
            );
        }
    }
}
