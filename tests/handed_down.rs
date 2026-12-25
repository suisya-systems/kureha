//! kureha#349: a model child gets no file that kureha was started with. A shell that holds a
//! protected file open hands it to what it starts, and Landlock judges the opening of a file, not a
//! read through a descriptor that is open already. Whether the macOS sandbox does was not measured:
//! the child must not have the descriptor at all.
//!
//! This program plays three parts. The test holds two protected files open and starts this program
//! again as kureha, which builds the model as `run_bot` does; the model child is this program once
//! more, and says what it finds at the two descriptors. A model with neither isolation nor bound is
//! the control: it reads both files. The built `kureha bot` is not used: it would call Discord.

mod common;

use kureha::bot::isolate::Isolation;
use kureha::bot::netns::Bound;
use kureha::bot::{ChildModel, Children, Model};
use std::fs::File;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

/// Tells the second process which model to ask, and the descriptors to try, split by a space.
const MODEL: &str = "KUREHA_TEST_HANDED_MODEL";
const FDS: &str = "KUREHA_TEST_HANDED_FDS";
const ANSWERED: &str = "<<answered>>";
/// The hang watchdog of a model child.
const WATCHDOG: Duration = Duration::from_secs(20);

/// The second process's soft limit of open files: one descriptor lies below it, one above.
const LIMIT: libc::rlim_t = 512;
const LOW: RawFd = 200;
const HIGH: RawFd = 700;

const TOKEN: &str = "content-token";
const KEY: &str = "content-key";

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn limits() -> libc::rlimit {
    let mut now = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: writes the limits into the local struct.
    let got = unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut now) };
    assert_eq!(got, 0, "{}", std::io::Error::last_os_error());
    now
}

/// Raises this process's soft limit of open files so that a descriptor can be copied to [`HIGH`].
fn raise_the_limit() {
    let mut wanted = limits();
    if wanted.rlim_cur < 1024 {
        wanted.rlim_cur = 1024;
        // SAFETY: reads the local struct.
        let set = unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &wanted) };
        assert_eq!(
            set,
            0,
            "the limit of open files cannot be raised to 1024: {}",
            std::io::Error::last_os_error()
        );
    }
}

/// `path`, open for reading at a descriptor from `least` up that a child inherits.
fn held(path: &Path, least: RawFd) -> OwnedFd {
    let file = File::open(path).unwrap();
    // SAFETY: copies the open file to a new descriptor, which belongs to no one else.
    unsafe {
        let fd = libc::fcntl(file.as_raw_fd(), libc::F_DUPFD, least);
        assert!(fd >= least, "{}", std::io::Error::last_os_error());
        OwnedFd::from_raw_fd(fd)
    }
}

/// This program in another of its parts: tests that do nothing where their variable is not set.
fn part(name: &str) -> Vec<String> {
    let program = std::env::current_exe().unwrap();
    let program = program.to_str().unwrap();
    [program, "--exact", name, "--nocapture"]
        .map(String::from)
        .into()
}

fn say(name: &str, value: &str) {
    println!("\n{name}={value};");
}

/// What [`say`] said of `name`.
fn said<'a>(answer: &'a str, name: &str) -> &'a str {
    answer
        .lines()
        .find_map(|l| l.strip_prefix(name)?.strip_prefix('=')?.strip_suffix(';'))
        .unwrap_or_else(|| panic!("no {name}: {answer}"))
}

/// What is at the descriptor `fd`: the file's text, or the error number.
fn text_at(fd: RawFd) -> String {
    let mut text = [0u8; 64];
    // SAFETY: reads at most the local buffer's length, from the file's start, through a
    // descriptor that may not be open.
    let n = unsafe { libc::pread(fd, text.as_mut_ptr().cast(), text.len(), 0) };
    match usize::try_from(n) {
        Ok(n) => String::from_utf8_lossy(&text[..n]).trim().to_string(),
        Err(_) => failed(),
    }
}

/// Whether `fd` is a descriptor of this process at all.
fn state_of(fd: RawFd) -> String {
    // SAFETY: a plain query of a descriptor that may not be open.
    match unsafe { libc::fcntl(fd, libc::F_GETFD) } {
        -1 => failed(),
        _ => "open".into(),
    }
}

fn failed() -> String {
    let error = std::io::Error::last_os_error();
    format!("error {}", error.raw_os_error().unwrap_or(0))
}

/// The code of the relay's answer to a tunnel to a host that is not allowed.
fn relay_code(url: &str) -> String {
    let addr = url.rsplit(['@', '/']).next().unwrap();
    let mut relay = TcpStream::connect(addr).unwrap();
    relay.set_read_timeout(Some(WATCHDOG)).unwrap();
    write!(relay, "CONNECT other.test:443 HTTP/1.1\r\n\r\n").unwrap();
    let mut answer = String::new();
    relay.read_to_string(&mut answer).unwrap();
    answer.split(' ').nth(1).unwrap_or("closed").to_string()
}

/// Not a test of its own: the model child, which is passed [`MODEL`].
#[test]
fn act_as_the_model() {
    if std::env::var_os(MODEL).is_none() {
        return;
    }
    let mut prompt = String::new();
    std::io::stdin().read_to_string(&mut prompt).unwrap();
    for fd in prompt.split_whitespace() {
        let number = fd.parse().unwrap();
        say(&format!("state-{fd}"), &state_of(number));
        say(&format!("text-{fd}"), &text_at(number));
    }
    if let Ok(url) = std::env::var("HTTPS_PROXY") {
        say("relay", &relay_code(&url));
    }
    say("prompt", prompt.trim());
}

/// Not a test of its own: kureha, started with the two files open.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn act_as_kureha() {
    let Ok(fds) = std::env::var(FDS) else {
        return;
    };
    assert_eq!(limits().rlim_cur, LIMIT);
    for fd in fds.split(' ') {
        assert_eq!(state_of(fd.parse().unwrap()), "open", "{fd} came to kureha");
    }
    let argv = part("act_as_the_model");
    let isolated = |argv| ChildModel::isolated(argv, Isolation::for_bot().unwrap());
    let model = match std::env::var(MODEL).unwrap().as_str() {
        "plain" => ChildModel::new(argv),
        "isolated" => isolated(argv),
        "bounded" => isolated(argv).with_bound(Bound::for_bot(vec!["api.test".into()]).unwrap()),
        other => panic!("{other}"),
    };
    let answer = model
        .with_env(vec![MODEL.into()])
        .ask_within(&Arc::new(Children::new()), fds, WATCHDOG)
        .await
        .unwrap();
    println!("{ANSWERED}\n{answer}");
}

/// What the model child of a kureha started with the descriptors `fds` said.
// Every wait of the second process has a deadline of its own.
#[allow(clippy::disallowed_methods)]
fn child_of(model: &str, root: &Path, fds: &str) -> String {
    let argv = part("act_as_kureha");
    let mut command = Command::new(&argv[0]);
    command
        .args(&argv[1..])
        .current_dir(root)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", root.join("home"))
        .env("TMPDIR", std::env::temp_dir())
        .env("KUREHA_DB", root.join("store/kureha.db"))
        .env("KUREHA_DISCORD_TOKEN_FILE", root.join("token/discord"))
        .env("KUREHA_DESK_DIR", root.join("outer/desk"))
        .env(MODEL, model)
        .env(FDS, fds);
    let lower = libc::rlimit {
        rlim_cur: LIMIT,
        ..limits()
    };
    // SAFETY: one plain system call on memory made before the fork.
    unsafe {
        command.pre_exec(move || match libc::setrlimit(libc::RLIMIT_NOFILE, &lower) {
            0 => Ok(()),
            _ => Err(std::io::Error::last_os_error()),
        });
    }
    let out = command.output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    let Some((_, answer)) = text.split_once(ANSWERED) else {
        let err = String::from_utf8_lossy(&out.stderr);
        panic!("{model}: the second process failed:\n{text}\n{err}")
    };
    answer.to_string()
}

#[test]
fn a_model_child_gets_no_file_that_kureha_was_started_with() {
    const NAME: &str = "a_model_child_gets_no_file_that_kureha_was_started_with";
    let root = std::env::temp_dir().join(format!("kureha-handed-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    for dir in ["home", "store", "token", "outer/desk"] {
        std::fs::create_dir_all(root.join(dir)).unwrap();
    }
    let root = Scratch(root.canonicalize().unwrap());
    let (token, key) = (root.0.join("token/discord"), root.0.join("outer/desk/key"));
    std::fs::write(&token, TOKEN).unwrap();
    std::fs::set_permissions(&token, std::fs::Permissions::from_mode(0o600)).unwrap();
    std::fs::write(&key, KEY).unwrap();
    // As in a first start, which makes the DB before the isolation.
    drop(kureha::store::open(&root.0.join("store/kureha.db")).unwrap());
    raise_the_limit();
    let (low, high) = (held(&token, LOW), held(&key, HIGH));
    let (low, high) = (low.as_raw_fd().to_string(), high.as_raw_fd().to_string());
    // Shadowed names keep both files open until the test ends.
    let fds = format!("{low} {high}");

    let control = child_of("plain", &root.0, &fds);
    for (fd, text) in [(&low, TOKEN), (&high, KEY)] {
        let got = said(&control, &format!("text-{fd}"));
        assert_eq!(got, text, "the control did not work");
    }

    if !common::sandbox_gate(NAME) {
        return;
    }
    let mut models = vec!["isolated"];
    // Only Linux needs a namespace for the bound.
    if cfg!(target_os = "macos") || common::namespace_gate(NAME) {
        models.push("bounded");
    }
    let closed = format!("error {}", libc::EBADF);
    let mut wrong = Vec::new();
    for model in models {
        let answer = child_of(model, &root.0, &fds);
        assert_eq!(said(&answer, "prompt"), fds, "{model}");
        for name in ["state", "text"] {
            for fd in [&low, &high] {
                let got = said(&answer, &format!("{name}-{fd}"));
                if got != closed {
                    wrong.push(format!("{model}: {name} of descriptor {fd}: {got}"));
                }
            }
        }
        if model == "bounded" {
            // On macOS the relay asks for its word first.
            let refusal = if cfg!(target_os = "macos") {
                "407"
            } else {
                "403"
            };
            assert_eq!(said(&answer, "relay"), refusal);
        }
    }
    assert!(wrong.is_empty(), "open in the model child: {wrong:#?}");
}
