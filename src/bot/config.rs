//! What `kureha bot` reads at start: the person's id, the model command and the bot token.
//!
//! The token comes only from a file readable by its owner alone, never from an environment
//! variable or an argument, which other processes of the user can read. It is held in [`Token`],
//! which never prints it.

use super::desk_folder::Fault;
use super::{calendar, mail};
use crate::Error;
use std::fmt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

/// The bot token. `Debug` and `Display` print `<redacted>`.
pub struct Token(String);

impl Token {
    /// The token itself, for the Discord client only.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

impl fmt::Display for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

/// Reads the token from `path`, refusing a file that group or others can read. No error names
/// the file's content.
pub fn read_token(path: &Path) -> Result<Token, Error> {
    let meta = std::fs::metadata(path)
        .map_err(|e| Error::Config(format!("token file {}: {e}", path.display())))?;
    if meta.permissions().mode() & 0o077 != 0 {
        return Err(Error::Config(format!(
            "token file {} is readable by group or others; chmod 600 it",
            path.display()
        )));
    }
    let raw = std::fs::read_to_string(path)
        .map_err(|e| Error::Config(format!("token file {}: {e}", path.display())))?;
    let token = raw.trim();
    if token.is_empty() {
        return Err(Error::Config(format!(
            "token file {} is empty",
            path.display()
        )));
    }
    Ok(Token(token.to_string()))
}

/// Where the token file is: `KUREHA_DISCORD_TOKEN_FILE`, else
/// `$XDG_CONFIG_HOME/kureha/discord-token`, else `$HOME/.config/kureha/discord-token`.
pub fn token_path() -> Result<PathBuf, Error> {
    token_path_by(&var)
}

/// The same, from the settings `var` gives; one set to nothing is not given.
pub(crate) fn token_path_by(
    var: &dyn Fn(&str) -> Option<std::ffi::OsString>,
) -> Result<PathBuf, Error> {
    if let Some(p) = var("KUREHA_DISCORD_TOKEN_FILE") {
        return Ok(PathBuf::from(p));
    }
    let config = match (var("XDG_CONFIG_HOME"), var("HOME")) {
        (Some(c), _) => PathBuf::from(c),
        (None, Some(h)) => PathBuf::from(h).join(".config"),
        (None, None) => {
            return Err(Error::Config(
                "neither KUREHA_DISCORD_TOKEN_FILE, XDG_CONFIG_HOME nor HOME is set".into(),
            ));
        }
    };
    Ok(config.join("kureha/discord-token"))
}

/// The person's Discord user id, from `KUREHA_PERSON_ID`.
pub fn person_id() -> Result<u64, Error> {
    let raw = var("KUREHA_PERSON_ID")
        .ok_or_else(|| Error::Config("KUREHA_PERSON_ID is not set".into()))?;
    raw.to_string_lossy()
        .trim()
        .parse()
        .map_err(|_| Error::Config("KUREHA_PERSON_ID is not a Discord user id".into()))
}

/// The model command, from `KUREHA_MODEL` as a JSON array of strings.
pub fn model_argv() -> Result<Vec<String>, Error> {
    model_argv_by(&var)
}

/// The same, from the settings `var` gives; one set to nothing is not given.
pub(crate) fn model_argv_by(
    var: &dyn Fn(&str) -> Option<std::ffi::OsString>,
) -> Result<Vec<String>, Error> {
    let raw = var("KUREHA_MODEL").ok_or_else(|| Error::Config("KUREHA_MODEL is not set".into()))?;
    let argv: Vec<String> = serde_json::from_str(&raw.to_string_lossy())
        .map_err(|_| Error::Config("KUREHA_MODEL is not a JSON array of strings".into()))?;
    if argv.is_empty() {
        return Err(Error::Config("KUREHA_MODEL is empty".into()));
    }
    Ok(argv)
}

/// The programs the person declared, by name, as models without tools of their own
/// (kureha#161): `KUREHA_MODEL_NO_TOOLS`, names separated by commas; unset, none. A name counts
/// only when it equals the first word of `KUREHA_MODEL` as written.
pub fn model_no_tools() -> Vec<String> {
    var("KUREHA_MODEL_NO_TOOLS")
        .map(|raw| {
            raw.to_string_lossy()
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
                .collect()
        })
        .unwrap_or_default()
}

/// The day's cap of model calls, from `KUREHA_DAILY_CAP` (a whole number; default 200).
pub fn daily_cap() -> Result<u32, Error> {
    daily_cap_by(&var)
}

/// The settings a reader takes its values from; one set to nothing is not given.
pub(crate) type Var<'a> = &'a dyn Fn(&str) -> Option<std::ffi::OsString>;

/// [`daily_cap`], from the settings `var` gives.
pub(crate) fn daily_cap_by(var: Var) -> Result<u32, Error> {
    match var("KUREHA_DAILY_CAP") {
        None => Ok(super::cap::DEFAULT_DAILY_CAP),
        Some(raw) => raw
            .to_string_lossy()
            .trim()
            .parse()
            .map_err(|_| Error::Config("KUREHA_DAILY_CAP is not a whole number".into())),
    }
}

/// The most of the day's model calls that judging mail and writing drafts take together, from
/// `KUREHA_MAIL_DAILY_CAP` (a whole number); unset, the default of `cap.rs`.
pub fn mail_daily_cap() -> Result<Option<u32>, Error> {
    mail_daily_cap_by(&var)
}

/// [`mail_daily_cap`], from the settings `var` gives.
pub(crate) fn mail_daily_cap_by(var: Var) -> Result<Option<u32>, Error> {
    var("KUREHA_MAIL_DAILY_CAP")
        .map(|raw| {
            raw.to_string_lossy()
                .trim()
                .parse()
                .map_err(|_| Error::Config("KUREHA_MAIL_DAILY_CAP is not a whole number".into()))
        })
        .transpose()
}

/// How long makiba may stay unreadable before the person is told, from
/// `KUREHA_UNREADABLE_MINUTES` (a whole number of minutes, at least 1; default 10).
pub fn unreadable_limit() -> Result<std::time::Duration, Error> {
    unreadable_limit_by(&var)
}

/// [`unreadable_limit`], from the settings `var` gives.
pub(crate) fn unreadable_limit_by(var: Var) -> Result<std::time::Duration, Error> {
    match var("KUREHA_UNREADABLE_MINUTES") {
        None => Ok(super::health::DEFAULT_LIMIT),
        Some(raw) => match raw.to_string_lossy().trim().parse::<u64>() {
            Ok(m) if m >= 1 && m.checked_mul(60).is_some() => {
                Ok(std::time::Duration::from_secs(m * 60))
            }
            _ => Err(Error::Config(
                "KUREHA_UNREADABLE_MINUTES is not a whole number of minutes, at least 1".into(),
            )),
        },
    }
}

/// How long a connector may go unread before the person is told, from `KUREHA_STALE_MINUTES` (a
/// whole number of minutes, at least 1; default 60).
pub fn stale_limit() -> Result<std::time::Duration, Error> {
    stale_limit_by(&var)
}

/// [`stale_limit`], from the settings `var` gives.
pub(crate) fn stale_limit_by(var: Var) -> Result<std::time::Duration, Error> {
    match var("KUREHA_STALE_MINUTES") {
        None => Ok(super::connector::DEFAULT_LIMIT),
        Some(raw) => match raw.to_string_lossy().trim().parse::<u64>() {
            Ok(m) if m >= 1 && m.checked_mul(60).is_some() => {
                Ok(std::time::Duration::from_secs(m * 60))
            }
            _ => Err(Error::Config(
                "KUREHA_STALE_MINUTES is not a whole number of minutes, at least 1".into(),
            )),
        },
    }
}

/// How long no new mail may arrive before the person is told, from `KUREHA_MAIL_SILENT_HOURS` (a
/// whole number of hours, at least 1; default 24).
pub fn mail_silent_limit() -> Result<std::time::Duration, Error> {
    mail_silent_limit_by(&var)
}

/// [`mail_silent_limit`], from the settings `var` gives.
pub(crate) fn mail_silent_limit_by(var: Var) -> Result<std::time::Duration, Error> {
    match var("KUREHA_MAIL_SILENT_HOURS") {
        None => Ok(super::connector::DEFAULT_SILENT_LIMIT),
        Some(raw) => match raw.to_string_lossy().trim().parse::<u64>() {
            Ok(h) if h >= 1 && h.checked_mul(3600).is_some() => {
                Ok(std::time::Duration::from_secs(h * 3600))
            }
            _ => Err(Error::Config(
                "KUREHA_MAIL_SILENT_HOURS is not a whole number of hours, at least 1".into(),
            )),
        },
    }
}

/// The file in which the program that fetches the mail says how its fetches went, from
/// `KUREHA_MAIL_STATUS` (`mail_fetch.rs`); `None` when the person set none.
pub fn mail_status() -> Option<PathBuf> {
    var("KUREHA_MAIL_STATUS").map(PathBuf::from)
}

/// The file in which a program outside puts the events it fetched, from `KUREHA_CALENDAR`
/// (`calendar.rs`); `None` when the person set none.
pub fn calendar() -> Option<PathBuf> {
    var(calendar::SETTING).map(PathBuf::from)
}

/// How often the mail folder is read, from `KUREHA_MAIL_MINUTES` (a whole number of minutes, at
/// least 1; default 5).
pub fn mail_interval() -> Result<std::time::Duration, Error> {
    mail_interval_by(&var)
}

/// [`mail_interval`], from the settings `var` gives.
pub(crate) fn mail_interval_by(var: Var) -> Result<std::time::Duration, Error> {
    match var("KUREHA_MAIL_MINUTES") {
        None => Ok(super::awaited::DEFAULT_INTERVAL),
        Some(raw) => match raw.to_string_lossy().trim().parse::<u64>() {
            Ok(m) if m >= 1 && m.checked_mul(60).is_some() => {
                Ok(std::time::Duration::from_secs(m * 60))
            }
            _ => Err(Error::Config(
                "KUREHA_MAIL_MINUTES is not a whole number of minutes, at least 1".into(),
            )),
        },
    }
}

/// The mail window in days, from `KUREHA_MAIL_WINDOW_DAYS` (a whole number of days, at least 1;
/// default 30).
pub fn mail_window() -> Result<i64, Error> {
    mail_window_by(&var)
}

/// [`mail_window`], from the settings `var` gives.
pub(crate) fn mail_window_by(var: Var) -> Result<i64, Error> {
    match var("KUREHA_MAIL_WINDOW_DAYS") {
        None => Ok(super::mail::DEFAULT_WINDOW_DAYS),
        Some(raw) => match raw.to_string_lossy().trim().parse::<i64>() {
            Ok(d) if d >= 1 => Ok(d),
            _ => Err(Error::Config(
                "KUREHA_MAIL_WINDOW_DAYS is not a whole number of days, at least 1".into(),
            )),
        },
    }
}

/// The person's time zone, in which a put-off to "tomorrow 9:00" is read, from
/// `KUREHA_TIME_ZONE` (an IANA name such as `Asia/Tokyo`); unset, the system's.
pub fn time_zone() -> Result<jiff::tz::TimeZone, Error> {
    time_zone_by(&var)
}

/// [`time_zone`], from the settings `var` gives.
pub(crate) fn time_zone_by(var: Var) -> Result<jiff::tz::TimeZone, Error> {
    match var("KUREHA_TIME_ZONE") {
        None => Ok(jiff::tz::TimeZone::system()),
        Some(raw) => {
            let name = raw.to_string_lossy();
            jiff::tz::TimeZone::get(name.trim()).map_err(|e| {
                Error::Config(format!("KUREHA_TIME_ZONE is not a known time zone: {e}"))
            })
        }
    }
}

/// How many earlier turns a DM's prompt carries, and how many characters of them at most, from
/// `KUREHA_HISTORY_TURNS` (default 10) and `KUREHA_HISTORY_CHARS` (default 4000); whole numbers.
pub fn history_limits() -> Result<(usize, usize), Error> {
    history_limits_by(&var)
}

/// [`history_limits`], from the settings `var` gives.
pub(crate) fn history_limits_by(var: Var) -> Result<(usize, usize), Error> {
    let number = |key: &str, default: usize| match var(key) {
        None => Ok(default),
        Some(raw) => raw
            .to_string_lossy()
            .trim()
            .parse::<usize>()
            .map_err(|_| Error::Config(format!("{key} is not a whole number"))),
    };
    Ok((
        number("KUREHA_HISTORY_TURNS", super::history::DEFAULT_TURNS)?,
        number("KUREHA_HISTORY_CHARS", super::history::DEFAULT_CHARS)?,
    ))
}

/// How many decisions a DM's prompt carries at most, and how many characters of them, from
/// `KUREHA_DECISIONS_FOUND` (1 to 10, default 3) and `KUREHA_DECISIONS_CHARS` (at least the length of the
/// longest decision, default 4000).
pub fn decision_limits() -> Result<(usize, usize), Error> {
    decision_limits_by(&var)
}

/// [`decision_limits`], from the settings `var` gives.
pub(crate) fn decision_limits_by(var: Var) -> Result<(usize, usize), Error> {
    use super::decision_answer::Limits;
    let number = |key: &str, default: usize, least: usize, most: usize| {
        let Some(raw) = var(key) else {
            return Ok(default);
        };
        let read = raw.to_string_lossy().trim().parse::<usize>().ok();
        read.filter(|n| (least..=most).contains(n)).ok_or_else(|| {
            let most = match most {
                usize::MAX => String::new(),
                most => format!(" and at most {most}"),
            };
            Error::Config(format!(
                "{key} is not a whole number of at least {least}{most}"
            ))
        })
    };
    let usual = Limits::default();
    Ok((
        number("KUREHA_DECISIONS_FOUND", usual.found, 1, Limits::MOST)?,
        number(
            "KUREHA_DECISIONS_CHARS",
            usual.chars,
            Limits::LEAST_CHARS,
            usize::MAX,
        )?,
    ))
}

/// The times of day the morning list goes out at, from `KUREHA_LIST_TIMES` (`HH:MM`, several
/// separated by commas; default `09:00`), read in the person's time zone.
pub fn list_times() -> Result<Vec<jiff::civil::Time>, Error> {
    list_times_by(&var)
}

/// [`list_times`], from the settings `var` gives.
pub(crate) fn list_times_by(var: Var) -> Result<Vec<jiff::civil::Time>, Error> {
    let Some(raw) = var("KUREHA_LIST_TIMES") else {
        return Ok(super::morning::default_list_times());
    };
    let raw = raw.to_string_lossy();
    let times: Result<Vec<_>, _> = raw
        .split(',')
        .map(|t| jiff::civil::Time::strptime("%H:%M", t.trim()))
        .collect();
    match times {
        Ok(times) if !times.is_empty() => Ok(times),
        _ => Err(Error::Config(
            "KUREHA_LIST_TIMES is not a comma-separated list of HH:MM times".into(),
        )),
    }
}

/// What the words for a part of the day mean in a request to be reminded (kureha#359): 朝, 昼, 夕方
/// and 夜.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimeWords {
    pub morning: jiff::civil::Time,
    pub noon: jiff::civil::Time,
    pub evening: jiff::civil::Time,
    pub night: jiff::civil::Time,
}

impl Default for TimeWords {
    fn default() -> Self {
        let at = |hour| jiff::civil::Time::constant(hour, 0, 0, 0);
        TimeWords {
            morning: at(9),
            noon: at(12),
            evening: at(17),
            night: at(20),
        }
    }
}

/// [`TimeWords`] from `KUREHA_TIME_MORNING`, `KUREHA_TIME_NOON`, `KUREHA_TIME_EVENING` and
/// `KUREHA_TIME_NIGHT` (`HH:MM`; default 09:00, 12:00, 17:00 and 20:00), read in the person's time
/// zone. Each must be later in the day than the one before.
pub fn time_words() -> Result<TimeWords, Error> {
    time_words_by(&var)
}

/// [`time_words`], from the settings `var` gives.
pub(crate) fn time_words_by(var: Var) -> Result<TimeWords, Error> {
    let mut words = TimeWords::default();
    let all = [
        ("KUREHA_TIME_MORNING", &mut words.morning),
        ("KUREHA_TIME_NOON", &mut words.noon),
        ("KUREHA_TIME_EVENING", &mut words.evening),
        ("KUREHA_TIME_NIGHT", &mut words.night),
    ];
    let mut before: Option<(&str, jiff::civil::Time)> = None;
    for (name, time) in all {
        if let Some(raw) = var(name) {
            *time = jiff::civil::Time::strptime("%H:%M", raw.to_string_lossy().trim())
                .map_err(|_| Error::Config(format!("{name} is not an HH:MM time")))?;
        }
        if let Some((earlier, _)) = before.filter(|(_, t)| *t >= *time) {
            return Err(Error::Config(format!("{name} is not later than {earlier}")));
        }
        before = Some((name, *time));
    }
    Ok(words)
}

/// The non-urgent notices (morning lists, returns of put-off entries) allowed a day, from
/// `KUREHA_NON_URGENT_CAP` (a whole number; default 3).
pub fn non_urgent_cap() -> Result<u32, Error> {
    non_urgent_cap_by(&var)
}

/// [`non_urgent_cap`], from the settings `var` gives.
pub(crate) fn non_urgent_cap_by(var: Var) -> Result<u32, Error> {
    match var("KUREHA_NON_URGENT_CAP") {
        None => Ok(super::morning::DEFAULT_NON_URGENT_CAP),
        Some(raw) => raw
            .to_string_lossy()
            .trim()
            .parse()
            .map_err(|_| Error::Config("KUREHA_NON_URGENT_CAP is not a whole number".into())),
    }
}

/// The model provider's API hosts the model child may reach (kureha#155), when
/// `KUREHA_MODEL_API_HOSTS` is not set.
pub const DEFAULT_API_HOSTS: &str = "api.anthropic.com";

/// The lines a name of `KUREHA_MODEL_ENV` gets when it does not read as a variable name, or is
/// one kureha sets for the child itself, in the person's language (Japanese).
const BAD_MODEL_ENV: &str = "KUREHA_MODEL_ENV の「{name}」は環境変数の名前として読めません（英数字と _ だけの名前を、カンマで区切って書いてください）";
const OWN_MODEL_ENV: &str = "KUREHA_MODEL_ENV の「{name}」は、kureha がモデルの子プロセスのために決める変数なので渡せません";

/// The variables kureha sets for a model child itself (kureha#155, kureha#160).
pub const MODEL_OWN_ENV: [&str; 6] = [
    "HOME",
    "TMPDIR",
    "HTTPS_PROXY",
    "https_proxy",
    "HTTP_PROXY",
    "http_proxy",
];

/// The variables the bot passes from its own environment to each model child besides `PATH`,
/// `HOME` and `LANG` (kureha#160: the child's `HOME` is fresh, so a CLI's credential comes this
/// way, e.g. `CLAUDE_CODE_OAUTH_TOKEN`), from `KUREHA_MODEL_ENV`; unset, none.
pub fn model_env() -> Result<Vec<String>, Error> {
    match var("KUREHA_MODEL_ENV") {
        None => Ok(Vec::new()),
        Some(raw) => parse_model_env(&raw.to_string_lossy()),
    }
}

/// Reads a comma-separated list of variable names (letters, digits and `_`, not starting with
/// a digit); empty parts are skipped. A name that does not read, or one of
/// [`MODEL_OWN_ENV`], refuses the whole list, naming it.
pub fn parse_model_env(raw: &str) -> Result<Vec<String>, Error> {
    let mut names = Vec::new();
    for name in raw.split(',').map(str::trim).filter(|n| !n.is_empty()) {
        let reads = name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            && !name.starts_with(|c: char| c.is_ascii_digit());
        if !reads {
            return Err(Error::Config(BAD_MODEL_ENV.replace("{name}", name)));
        }
        if MODEL_OWN_ENV.contains(&name) {
            return Err(Error::Config(OWN_MODEL_ENV.replace("{name}", name)));
        }
        if !names.iter().any(|n| n == name) {
            names.push(name.to_string());
        }
    }
    Ok(names)
}

/// The line a host name of `KUREHA_MODEL_API_HOSTS` that does not read gets, in the person's
/// language (Japanese). `{host}` is the name as given.
const BAD_API_HOST: &str = "KUREHA_MODEL_API_HOSTS の「{host}」はホスト名として読めません（英数字、ハイフン、ドットだけのホスト名を、カンマで区切って書いてください）";

/// The hosts the model child may reach through the bot's relay, port 443 always, from
/// `KUREHA_MODEL_API_HOSTS` (host names separated by commas); unset, [`DEFAULT_API_HOSTS`].
pub fn model_api_hosts() -> Result<Vec<String>, Error> {
    match var("KUREHA_MODEL_API_HOSTS") {
        None => parse_api_hosts(DEFAULT_API_HOSTS),
        Some(raw) => parse_api_hosts(&raw.to_string_lossy()),
    }
}

/// Reads a comma-separated list of host names, lower-cased. A name is letters, digits, `-` and
/// `.`, holds at least one letter (so no IP literal), and neither starts nor ends with `-` or
/// `.`; no port. Any other refuses the whole list, naming it.
pub fn parse_api_hosts(raw: &str) -> Result<Vec<String>, Error> {
    let mut hosts = Vec::new();
    for name in raw.split(',') {
        let name = name.trim();
        if !is_host_name(name) {
            return Err(Error::Config(BAD_API_HOST.replace("{host}", name)));
        }
        let name = name.to_ascii_lowercase();
        if !hosts.contains(&name) {
            hosts.push(name);
        }
    }
    Ok(hosts)
}

/// Whether `name` reads as a host name, as [`parse_api_hosts`] takes one.
pub fn is_host_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 253
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
        && name.bytes().any(|b| b.is_ascii_alphabetic())
        && !name.starts_with(['-', '.'])
        && !name.ends_with(['-', '.'])
        && !name.contains("..")
}

/// The first of the four ports the pages listen at (kureha#261).
pub const PAGE_PORT: &str = "KUREHA_PAGE_PORT";

/// The lowest and highest first port: below the ports macOS and Windows hand out by themselves.
const PAGE_PORTS: std::ops::RangeInclusive<u16> = 1024..=49148;

/// The ports from 1024 up that a browser refuses to open (Fetch standard, port blocking).
const BROWSER_BLOCKED: [u16; 19] = [
    1719, 1720, 1723, 2049, 3659, 4045, 4190, 5060, 5061, 6000, 6566, 6665, 6666, 6667, 6668, 6669,
    6679, 6697, 10080,
];

/// Where the pages listen.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PagePort {
    /// Each at a port the system picks.
    #[default]
    Unset,
    /// At four ports from this one on.
    At(u16),
    /// The setting does not read: no page opens.
    Wrong,
}

/// The value of `KUREHA_PAGE_PORT`: a first port all four of whose ports a browser opens.
pub fn parse_page_port(raw: &str) -> PagePort {
    match raw.trim().parse::<u16>() {
        Ok(first)
            if PAGE_PORTS.contains(&first)
                && !(first..first + 4).any(|p| BROWSER_BLOCKED.contains(&p)) =>
        {
            PagePort::At(first)
        }
        _ => PagePort::Wrong,
    }
}

/// `KUREHA_PAGE_PORT`; unset or set to nothing, [`PagePort::Unset`].
pub fn page_port() -> PagePort {
    var("KUREHA_PAGE_PORT").map_or(PagePort::Unset, |v| parse_page_port(&v.to_string_lossy()))
}

/// `KUREHA_ANSWER_BUTTONS`: whether the DM offers yes and no buttons that answer at makiba. Only
/// `on` turns them on; an `Err` holds another value that was set, which leaves them off.
pub fn answer_buttons() -> Result<bool, String> {
    match var("KUREHA_ANSWER_BUTTONS") {
        None => Ok(false),
        Some(v) if v == "on" => Ok(true),
        Some(v) if v == "off" => Ok(false),
        Some(v) => Err(v.to_string_lossy().into_owned()),
    }
}

/// The outside program that looks into questions, as the settings name it (kureha#317).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Desk {
    /// Whether `KUREHA_DESK`, its command, is set. `src/gate/job.rs` runs it for the jobs.
    pub(crate) set: bool,
    /// Its folder, `KUREHA_DESK_DIR`: a full path that is text.
    pub(crate) dir: Option<PathBuf>,
}

/// `KUREHA_DESK` and `KUREHA_DESK_DIR`, from the settings `var` gives; one set to nothing is not
/// given. The first needs the second.
pub(crate) fn desk(var: &dyn Fn(&str) -> Option<std::ffi::OsString>) -> Result<Desk, Fault> {
    let set = var("KUREHA_DESK").is_some();
    let Some(dir) = var("KUREHA_DESK_DIR") else {
        return if set {
            Err(Fault::Unset)
        } else {
            Ok(Desk { set, dir: None })
        };
    };
    match dir.to_str() {
        Some(d) if d.starts_with('/') && !d.chars().any(char::is_control) => Ok(Desk {
            set,
            dir: Some(PathBuf::from(d)),
        }),
        _ => Err(Fault::NotAPath),
    }
}

/// The folders that programs outside put what they fetched in, from the settings `var` gives
/// (kureha#441): no model child reads them (`desk_folder.rs`). Today those of the mail, and the one
/// that the file of `KUREHA_CALENDAR` is in (kureha#444). A path of that file that is not full is never
/// read (`calendar.rs`), so it has no folder. They are named whether they are there or not.
pub(crate) fn fetched_into(
    var: &dyn Fn(&str) -> Option<std::ffi::OsString>,
    root: &Path,
) -> Vec<PathBuf> {
    let mut out = mail_into(var, root);
    let file = var(calendar::SETTING).map(PathBuf::from);
    let file = file.filter(|f| f.is_absolute());
    out.extend(file.and_then(|f| f.parent().map(Path::to_path_buf)));
    out
}

/// The folders of `KUREHA_MAIL_DIR`, a relative one read from `root`, each with its `cur`, `new` and
/// `tmp`: any of these may be a link, and then what is in it lies outside the folder.
pub(crate) fn mail_into(
    var: &dyn Fn(&str) -> Option<std::ffi::OsString>,
    root: &Path,
) -> Vec<PathBuf> {
    let mail = var(mail::SETTING).filter(|v| !v.is_empty());
    let folders = mail.map(|v| mail::folders(Path::new(&v)));
    let mut out = Vec::new();
    for folder in folders.unwrap_or_default() {
        let folder = root.join(folder);
        let parts = ["cur", "new", "tmp"].map(|part| folder.join(part));
        out.push(folder);
        out.extend(parts);
    }
    out
}

fn var(k: &str) -> Option<std::ffi::OsString> {
    std::env::var_os(k).filter(|v| !v.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(name: &str, mode: u32, content: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!("kureha-{name}-{}", std::process::id()));
        std::fs::write(&path, content).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
        path
    }

    #[test]
    fn a_token_file_readable_by_others_is_refused_without_naming_the_token() {
        let path = file("open-token", 0o644, "secret-value\n");
        let err = read_token(&path).unwrap_err().to_string();
        let _ = std::fs::remove_file(&path);
        assert!(err.contains("readable by group or others"), "{err}");
        assert!(!err.contains("secret-value"));
    }

    #[test]
    fn a_private_token_file_is_read_and_never_printed() {
        let path = file("private-token", 0o600, "secret-value\n");
        let token = read_token(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        assert_eq!(token.expose(), "secret-value");
        assert_eq!(format!("{token} {token:?}"), "<redacted> <redacted>");
    }
}
