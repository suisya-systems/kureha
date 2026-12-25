//! `kureha service install | uninstall` on macOS: a LaunchAgent of the logged-in user that runs
//! this executable's `bot --env-file <settings file>` (kureha#222). Built on every system, so that
//! Linux CI holds its text and logic; `main.rs` uses it on macOS only.
//!
//! launchd has no counterpart to systemd's `EnvironmentFile` and no journal, so kureha does both
//! itself: it reads the settings file ([`parse_env`]) and writes its output to a log of its own,
//! `~/Library/Logs/kureha/kureha.log`, at most two files of [`LOG_LIMIT`] bytes each
//! ([`BoundedLog`]). The service's own file holds two paths and nothing from the settings file.
//! A log write that fails drops that output; one that stalls blocks the bot's next print once the
//! pipe is full, as a stalled journal does.

use crate::Error;
use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

/// The name launchd knows the service by.
pub const LABEL: &str = "io.github.suisya-systems.kureha";
/// The most bytes the log, and the one kept before it, hold each.
pub const LOG_LIMIT: u64 = 5 * 1024 * 1024;
/// The `PATH` launchd gives a LaunchAgent.
pub const DEFAULT_PATH: &str = "/usr/bin:/bin:/usr/sbin:/sbin";

// The fixed texts of this module, in the person's language (Japanese).
const NOT_UTF8: &str = "パスが UTF-8 ではないため、サービスの定義に書けません：{path}";
const NO_HOME: &str = "HOME が設定されていないため、サービスの置き場所が決まりません";
const BAD_LINE: &str =
    "設定ファイルの{line}行目を読めません（値は1行で書き、引用符はその行で閉じてください）";
const NOT_TEXT: &str = "設定ファイルが UTF-8 の文字列ではありません";
const NO_FILE: &str = "設定ファイル {path} を読めません：{error}";
const INSTALLED: &str = "{plist} を書きました\n設定はここから読みます：{env}\n出力はここに書きます：{log}\n次の2行を実行してください：\n  launchctl enable gui/{uid}/{label}\n  launchctl bootstrap gui/{uid} {quoted}\nすでに読み込まれている場合は、先にこれを実行してください：\n  launchctl bootout gui/{uid}/{label}\n";
const REMOVED: &str =
    "{plist} を削除しました\n次の行を実行してください：\n  launchctl bootout gui/{uid}/{label}\n";

fn config(text: String) -> Error {
    Error::Config(text)
}

fn utf8(p: &Path) -> Result<&str, Error> {
    p.to_str()
        .ok_or_else(|| config(NOT_UTF8.replace("{path}", &p.to_string_lossy())))
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// The text of the LaunchAgent for `exe` and the settings file `env_file`.
pub fn plist_text(exe: &Path, env_file: &Path) -> Result<String, Error> {
    let exe = escape(utf8(exe)?);
    let env_file = escape(utf8(env_file)?);
    Ok(format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>{LABEL}</string>
  <key>ProgramArguments</key>
  <array>
    <string>{exe}</string>
    <string>bot</string>
    <string>--env-file</string>
    <string>{env_file}</string>
  </array>
  <key>RunAtLoad</key>
  <true/>
  <key>KeepAlive</key>
  <dict>
    <key>SuccessfulExit</key>
    <false/>
  </dict>
  <key>ThrottleInterval</key>
  <integer>60</integer>
</dict>
</plist>
"#
    ))
}

/// The settings file a LaunchAgent written by [`plist_text`] names.
pub fn env_file_of_plist(text: &str) -> Option<PathBuf> {
    let (_, after) = text.split_once("<string>--env-file</string>")?;
    let (_, after) = after.split_once("<string>")?;
    let (value, _) = after.split_once("</string>")?;
    Some(PathBuf::from(
        value
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&amp;", "&"),
    ))
}

fn under_home(home: Option<OsString>, rest: &str) -> Result<PathBuf, Error> {
    home.filter(|v| !v.is_empty())
        .map(|h| PathBuf::from(h).join(rest))
        .ok_or_else(|| config(NO_HOME.into()))
}

/// The LaunchAgent's file, from the given `HOME`.
pub fn plist_file_in(home: Option<OsString>) -> Result<PathBuf, Error> {
    under_home(home, &format!("Library/LaunchAgents/{LABEL}.plist"))
}

/// The service's log, from the given `HOME`.
pub fn log_file_in(home: Option<OsString>) -> Result<PathBuf, Error> {
    under_home(home, "Library/Logs/kureha/kureha.log")
}

/// A word of a shell line, quoted when it needs it.
fn shell_word(s: &str) -> String {
    if s.chars()
        .all(|c| c.is_ascii_alphanumeric() || "/._-".contains(c))
    {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

/// Writes the LaunchAgent and returns what to tell the person, the lines for user `uid` to run
/// included. It runs nothing.
pub fn install(
    plist: &Path,
    exe: &Path,
    env_file: &Path,
    log: &Path,
    uid: u32,
) -> Result<String, Error> {
    let text = plist_text(exe, env_file)?;
    let quoted = shell_word(utf8(plist)?);
    if let Some(dir) = plist.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(plist, text)?;
    Ok(INSTALLED
        .replace("{uid}", &uid.to_string())
        .replace("{label}", LABEL)
        .replace("{env}", &env_file.to_string_lossy())
        .replace("{log}", &log.to_string_lossy())
        .replace("{plist}", &plist.to_string_lossy())
        .replace("{quoted}", &quoted))
}

/// Removes the LaunchAgent's file (one that is not there is not an error) and returns what to
/// tell the person. The log stays.
pub fn uninstall(plist: &Path, uid: u32) -> Result<String, Error> {
    match std::fs::remove_file(plist) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    Ok(REMOVED
        .replace("{uid}", &uid.to_string())
        .replace("{label}", LABEL)
        .replace("{plist}", &plist.to_string_lossy()))
}

/// The value after `=`, as systemd reads it on one line; `None` when it would read on differently
/// (a continuation, an unclosed quote, text after a closing quote).
fn value(raw: &str) -> Option<String> {
    let raw = raw.trim_start_matches([' ', '\t']);
    let mut chars = raw.chars();
    let mut out = String::new();
    match raw.chars().next() {
        Some(quote @ ('\'' | '"')) => {
            chars.next();
            loop {
                match chars.next()? {
                    c if c == quote => break,
                    '\\' if quote == '"' => {
                        let next = chars.next()?;
                        if !matches!(next, '"' | '\\' | '`' | '$') {
                            out.push('\\');
                        }
                        out.push(next);
                    }
                    c => out.push(c),
                }
            }
            chars.as_str().trim().is_empty().then_some(out)
        }
        _ => {
            // Trailing white space is dropped unless a backslash holds it.
            let mut kept = 0;
            while let Some(c) = chars.next() {
                match c {
                    '\\' => {
                        out.push(chars.next()?);
                        kept = out.len();
                    }
                    ' ' | '\t' => out.push(c),
                    c => {
                        out.push(c);
                        kept = out.len();
                    }
                }
            }
            out.truncate(kept);
            Some(out)
        }
    }
}

/// Whether the text after `=` is the value itself, or the value inside one pair of quotes.
fn as_written(raw: &str, value: &str) -> bool {
    let unquoted = ['"', '\'']
        .into_iter()
        .find_map(|quote| raw.strip_prefix(quote)?.strip_suffix(quote));
    raw == value || unquoted == Some(value)
}

/// One variable of the settings file.
pub(crate) struct Line {
    pub(crate) name: String,
    pub(crate) value: String,
    /// Whether the line shows the value as it is read (kureha#350).
    pub(crate) as_written: bool,
}

/// Reads the settings file as systemd's `EnvironmentFile` reads its single-line forms. Anything
/// it would read differently refuses the whole file, naming the line and never what it holds.
pub fn parse_env(text: &str) -> Result<Vec<(String, String)>, Error> {
    let lines = parse_lines(text)?;
    Ok(lines.into_iter().map(|l| (l.name, l.value)).collect())
}

fn parse_lines(text: &str) -> Result<Vec<Line>, Error> {
    let mut vars = Vec::new();
    for (i, line) in text.split('\n').enumerate() {
        let bad = || config(BAD_LINE.replace("{line}", &(i + 1).to_string()));
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line.contains(['\r', '\0']) {
            return Err(bad());
        }
        let line = line.trim_start_matches([' ', '\t']);
        if line.is_empty() {
            continue;
        }
        if line.starts_with(['#', ';']) {
            if line.ends_with('\\') {
                return Err(bad());
            }
            continue;
        }
        let (name, raw) = line.split_once('=').ok_or_else(bad)?;
        let name = name.trim_end_matches([' ', '\t']);
        let reads = !name.is_empty()
            && !name.starts_with(|c: char| c.is_ascii_digit())
            && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
        if !reads {
            return Err(bad());
        }
        let value = value(raw).ok_or_else(bad)?;
        vars.push(Line {
            name: name.to_string(),
            as_written: as_written(raw, &value),
            value,
        });
    }
    Ok(vars)
}

/// The variables of the settings file at `path`; a file that is not there is an error.
pub fn read_env_file(path: &Path) -> Result<Vec<(String, String)>, Error> {
    let lines = read_env_lines(path)?;
    Ok(lines.into_iter().map(|l| (l.name, l.value)).collect())
}

/// As `read_env_file`, with what each line shows.
pub(crate) fn read_env_lines(path: &Path) -> Result<Vec<Line>, Error> {
    let bytes = std::fs::read(path).map_err(|e| {
        config(
            NO_FILE
                .replace("{path}", &path.to_string_lossy())
                .replace("{error}", &e.to_string()),
        )
    })?;
    parse_lines(std::str::from_utf8(&bytes).map_err(|_| config(NOT_TEXT.into()))?)
}

/// The log: `path`, and `path` with `.1` for what came before; neither passes the limit.
pub struct BoundedLog {
    path: PathBuf,
    file: File,
    len: u64,
    limit: u64,
}

fn open_log(path: &Path) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .append(true)
        .create(true)
        .mode(0o600)
        .open(path)?;
    file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    Ok(file)
}

/// Cuts a file over the limit to its last `limit` bytes.
fn cut(file: &mut File, limit: u64) -> io::Result<u64> {
    let len = file.metadata()?.len();
    if len <= limit {
        return Ok(len);
    }
    let mut tail = Vec::new();
    file.seek(SeekFrom::Start(len - limit))?;
    (&mut *file).take(limit).read_to_end(&mut tail)?;
    file.set_len(0)?;
    file.write_all(&tail)?;
    Ok(tail.len() as u64)
}

impl BoundedLog {
    /// Opens the log, making its folder (the person's alone). A file already over the limit is
    /// cut to its last part.
    pub fn open(path: &Path, limit: u64) -> io::Result<BoundedLog> {
        if let Some(dir) = path.parent() {
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(dir)?;
        }
        let before = Self::before(path);
        if before.exists() {
            cut(&mut open_log(&before)?, limit)?;
        }
        let mut file = open_log(path)?;
        let len = cut(&mut file, limit)?;
        Ok(BoundedLog {
            path: path.to_path_buf(),
            file,
            len,
            limit: limit.max(1),
        })
    }

    fn before(path: &Path) -> PathBuf {
        let mut name = path.as_os_str().to_owned();
        name.push(".1");
        PathBuf::from(name)
    }

    fn rotate(&mut self) -> io::Result<()> {
        std::fs::rename(&self.path, Self::before(&self.path))?;
        self.file = open_log(&self.path)?;
        self.len = 0;
        Ok(())
    }
}

impl Write for BoundedLog {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.len > 0 && self.len.saturating_add(buf.len() as u64) > self.limit {
            self.rotate()?;
        }
        let room = (self.limit - self.len).min(buf.len() as u64) as usize;
        let n = self.file.write(&buf[..room])?;
        self.len += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

/// Holds stdout and stderr on the log; dropping it lets go of them and waits, briefly, for what
/// was said to be written.
pub struct LogGuard {
    done: mpsc::Receiver<()>,
}

fn onto_output(fd: i32) -> io::Result<()> {
    for target in [libc::STDOUT_FILENO, libc::STDERR_FILENO] {
        // SAFETY: `dup2` takes two descriptor numbers; `fd` is open for the whole call.
        if unsafe { libc::dup2(fd, target) } < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

/// Points this process's stdout and stderr at `log`, through a pipe that one thread reads.
pub fn redirect(mut log: BoundedLog) -> io::Result<LogGuard> {
    let (mut reader, writer) = io::pipe()?;
    let (sent, done) = mpsc::channel();
    std::thread::Builder::new()
        .name("log".into())
        .spawn(move || {
            let mut buf = [0u8; 8192];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) => break,
                    // A write that fails drops this output; the pipe is still drained.
                    Ok(n) => drop(log.write_all(&buf[..n])),
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                    Err(_) => break,
                }
            }
            let _ = sent.send(());
        })?;
    onto_output(writer.as_raw_fd())?;
    Ok(LogGuard { done })
}

impl Drop for LogGuard {
    fn drop(&mut self) {
        let _ = io::stdout().flush();
        if let Ok(null) = OpenOptions::new().write(true).open("/dev/null")
            && onto_output(null.as_raw_fd()).is_ok()
        {
            // A child that still holds the pipe keeps it open: do not wait for it for ever.
            let _ = self.done.recv_timeout(Duration::from_secs(2));
        }
    }
}
