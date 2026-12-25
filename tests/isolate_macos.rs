//! kureha#111: on macOS the model child cannot open the DB, the files named after it or the
//! token, whatever way it tries, and writes only in its own folder. kureha#221: it reaches the
//! network only through the bot's relay, which asks for a word that only this child was given.
//!
//! The first part holds the profile's text, its parameters and the relay's word on every system.
//! The second part (`macos`) runs real children under the system's sandbox. There every refusal is
//! shown three ways: the same command works outside the sandbox; inside it fails with the system's
//! own words (or error number) for a refusal; and what it could have changed is looked at from
//! outside. No outside host is used: the API host is a made-up name (`api.test`) that the test's
//! own dial maps to a stand-in server, and the outside addresses are never-routed ones.
//!
//! The profile also lets a child reach the relay's port on the machine's own addresses. That is a
//! known gap (`src/bot/netns_macos.rs`); no test here tries it, as such a connect may hang.

mod common;

use kureha::bot::egress::{self, Dial, OnRefused, Word};
use kureha::bot::seatbelt::{Protected, SANDBOX_EXEC, other_place};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

const API: &str = "api.test";
/// The hang watchdog of every wait on another side.
const WATCHDOG: Duration = Duration::from_secs(20);

/// A fresh folder of its own under the temp folder, by its real path; removed on drop. The name
/// is short: a Unix socket's path in it must fit.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Scratch {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let d = std::env::temp_dir().join(format!(
            "k111-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        Scratch(d.canonicalize().unwrap())
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn s(p: &Path) -> String {
    p.to_str().unwrap().to_string()
}

/// The profile's top-level rules, each as its text, comments dropped.
fn rules(profile: &str) -> Vec<String> {
    let text: String = profile
        .lines()
        .map(|l| l.split(';').next().unwrap())
        .collect::<Vec<_>>()
        .join("\n");
    let (mut out, mut depth, mut rule) = (Vec::new(), 0, String::new());
    for c in text.chars() {
        depth += i32::from(c == '(');
        if depth > 0 {
            rule.push(c);
        }
        if c == ')' {
            depth -= 1;
            assert!(depth >= 0, "{profile}");
            if depth == 0 {
                out.push(std::mem::take(&mut rule));
            }
        }
    }
    assert_eq!(depth, 0, "{profile}");
    out
}

/// `allow` or `deny`, and the operations the rule names.
fn operations(rule: &str) -> (&str, Vec<&str>) {
    let head = rule.trim_start_matches('(').trim_end_matches(')');
    let mut words = head.split('(').next().unwrap().split_whitespace();
    let verb = words.next().unwrap();
    (verb, words.collect())
}

fn protected_in(dir: &Path) -> Protected {
    std::fs::create_dir_all(dir.join("links")).unwrap();
    std::fs::create_dir_all(dir.join("store")).unwrap();
    std::fs::write(dir.join("store/real.db"), "db").unwrap();
    std::fs::write(dir.join("token"), "token").unwrap();
    std::os::unix::fs::symlink(dir.join("store/real.db"), dir.join("links/kureha.db")).unwrap();
    Protected::resolve(&dir.join("links/kureha.db"), &[dir.join("token")]).unwrap()
}

// A deny that names a wider operation than the allow it stands beside refuses nothing on macOS,
// so the two must name the same ones; and nothing after the deny may open the files again.
#[test]
fn the_profile_denies_the_protected_files_by_the_operations_it_allows() {
    let dir = Scratch::new();
    let profile = protected_in(&dir.0).profile();
    let rules = rules(&profile);
    assert_eq!(rules[0], "(version 1)");
    assert_eq!(rules[1], "(deny default)");

    let last = rules.last().unwrap();
    let (verb, denied) = operations(last);
    assert_eq!((verb, denied.is_empty()), ("deny", false), "{last}");
    let mut allowed: Vec<&str> = Vec::new();
    for rule in &rules[2..rules.len() - 1] {
        let (verb, ops) = operations(rule);
        for op in ops {
            assert!(op != "default" && op != "file*", "{rule}");
            if op.starts_with("file") {
                assert_eq!(verb, "allow", "{rule}");
                allowed.push(op);
            }
        }
    }
    allowed.sort_unstable();
    let mut denied = denied;
    denied.sort_unstable();
    assert_eq!(allowed, denied, "{profile}");
    for kind in ["DB0", "DB0_DATA", "DB1", "DB1_DATA"] {
        assert!(last.contains(&format!("(prefix (param \"{kind}\"))")));
    }
    for kind in ["FILE0", "FILE0_DATA"] {
        assert!(last.contains(&format!("(literal (param \"{kind}\"))")));
    }

    // Writing: the child's own folder and /dev/null.
    let writes: Vec<_> = rules
        .iter()
        .filter(|r| r.starts_with("(allow file-write*"))
        .collect();
    assert_eq!(
        writes,
        ["(allow file-write* (subpath (param \"OWN\")) (literal \"/dev/null\"))"]
    );
}

#[test]
fn the_profile_gives_no_network_no_job_and_one_system_service() {
    let dir = Scratch::new();
    let profile = protected_in(&dir.0).profile();
    let rules = rules(&profile);
    let mut services = Vec::new();
    for rule in &rules {
        let (verb, ops) = operations(rule);
        for op in ops.iter().filter(|_| verb == "allow") {
            assert!(!op.starts_with("network"), "{rule}");
            assert!(!op.starts_with("job"), "{rule}");
            assert!(!op.starts_with("system"), "{rule}");
            if op.starts_with("mach") {
                services.push(rule.as_str());
            }
        }
    }
    assert_eq!(
        services,
        ["(allow mach-lookup (global-name \"com.apple.system.opendirectoryd.libinfo\"))"]
    );
    // Other processes: denied with no filter, right after the child's own are allowed.
    let own = "(allow process-info* (target same-sandbox))";
    let at = rules.iter().position(|r| r == own).unwrap();
    assert_eq!(rules[at + 1], "(deny process-info*)");
    // The place for the network's rules stands before the protected files.
    let place = profile.find("kureha#221").expect("the marked place");
    let deny = profile.find("(deny file-read*").unwrap();
    assert!(place < deny, "{profile}");
}

#[test]
fn the_paths_are_parameters_and_each_is_named_in_both_its_places() {
    let dir = Scratch::new();
    let p = protected_in(&dir.0);
    let own = dir.0.join("o\"wn (x) 'q=1 が");
    assert!(!p.profile().contains(&s(&dir.0)), "{}", p.profile());

    let real = s(&dir.0.join("store/real.db"));
    let configured = s(&dir.0.join("links/kureha.db"));
    let token = s(&dir.0.join("token"));
    let expected: Vec<(String, String)> = [
        ("OWN", s(&own)),
        ("DB0", real.clone()),
        ("DB0_DATA", other_place(&real)),
        ("DB1", configured.clone()),
        ("DB1_DATA", other_place(&configured)),
        ("FILE0", token.clone()),
        ("FILE0_DATA", other_place(&token)),
    ]
    .map(|(k, v)| (k.to_string(), v))
    .into();
    assert_eq!(p.params(&own).unwrap(), expected);

    assert_eq!(other_place("/a/b"), "/System/Volumes/Data/a/b");
    assert_eq!(other_place("/System/Volumes/Data/a/b"), "/a/b");
    assert_eq!(
        other_place("/System/Volumes/Database"),
        "/System/Volumes/Data/System/Volumes/Database"
    );

    let argv = ["model".to_string(), "-p".to_string()];
    let line = p.command(&own, &argv).unwrap();
    assert_eq!(line[0], SANDBOX_EXEC);
    assert_eq!(line[0], "/usr/bin/sandbox-exec");
    assert_eq!(line[1..3], ["-p".to_string(), p.profile()]);
    let mut rest = Vec::new();
    for (k, v) in &expected {
        rest.extend(["-D".to_string(), format!("{k}={v}")]);
    }
    rest.extend(["--".to_string(), "model".to_string(), "-p".to_string()]);
    assert_eq!(line[3..], rest);
}

#[test]
fn a_path_the_profile_cannot_be_given_is_refused_in_japanese() {
    let dir = Scratch::new();
    let odd = dir.0.join("a\nb");
    std::fs::create_dir(&odd).unwrap();
    std::fs::write(odd.join("kureha.db"), "db").unwrap();
    std::fs::write(dir.0.join("kureha.db"), "db").unwrap();
    std::fs::write(dir.0.join("tok\ten"), "token").unwrap();
    let words = "はサンドボックスの規則に渡せません";
    let err = Protected::resolve(&odd.join("kureha.db"), &[]).unwrap_err();
    assert!(err.to_string().contains(words), "{err}");
    let err = Protected::resolve(&dir.0.join("kureha.db"), &[dir.0.join("tok\ten")]).unwrap_err();
    assert!(err.to_string().contains(words), "{err}");
    let good = Protected::resolve(&dir.0.join("kureha.db"), &[]).unwrap();
    let err = good.params(&odd).unwrap_err();
    assert!(err.to_string().contains(words), "{err}");
}

// The profile goes by path, so a second hard link would open the file.
#[test]
fn a_protected_file_with_a_second_hard_link_is_refused_in_japanese() {
    let dir = Scratch::new();
    let p = protected_in(&dir.0);
    for name in ["store/real.db-wal", "links/kureha.db.daily.2026-12-20"] {
        std::fs::write(dir.0.join(name), "side").unwrap();
    }
    std::fs::write(dir.0.join("store/other"), "plain").unwrap();
    std::fs::hard_link(dir.0.join("store/other"), dir.0.join("other-second")).unwrap();
    p.refuse_second_links().unwrap();

    for name in [
        "store/real.db",
        "store/real.db-wal",
        "links/kureha.db.daily.2026-12-20",
        "token",
    ] {
        let second = dir.0.join("second");
        std::fs::hard_link(dir.0.join(name), &second).unwrap();
        assert_eq!(
            p.refuse_second_links().unwrap_err().to_string(),
            format!(
                "{} にはハードリンクが 2 個あり、別の名前から読めてしまいます。余分なリンクを消してください",
                dir.0.join(name).display()
            )
        );
        std::fs::remove_file(&second).unwrap();
        p.refuse_second_links().unwrap();
    }
}

// The bound of the network is one rule in the marked place, and nothing else of the profile moves:
// what #111 holds of the files is held of a bounded child too.
#[test]
fn a_bounded_profile_adds_one_rule_for_the_relays_port_in_the_marked_place() {
    let dir = Scratch::new();
    let p = protected_in(&dir.0);
    let (plain, bounded) = (p.profile(), p.bounded_profile(51234));
    let mark = |text: &str| {
        let at = text.find("kureha#221").expect("the marked place");
        text[..at].rfind('\n').unwrap() + 1
    };
    assert_eq!(plain[..mark(&plain)], bounded[..mark(&bounded)]);
    let deny = |text: &str| text.find("(deny file-read* file-write*").unwrap();
    assert_eq!(plain[deny(&plain)..], bounded[deny(&bounded)..]);

    let (before, mut after) = (rules(&plain), rules(&bounded));
    let network: Vec<_> = after
        .iter()
        .filter(|r| operations(r).1.iter().any(|op| op.starts_with("network")))
        .cloned()
        .collect();
    let rule = "(allow network-outbound (remote tcp4 \"localhost:51234\"))";
    assert_eq!(network, [rule]);
    assert_eq!(after.iter().position(|r| r == rule), Some(after.len() - 2));
    after.retain(|r| r != rule);
    assert_eq!(after, before);

    // The command line is the same but for the profile.
    let own = dir.0.join("own");
    let argv = ["model".to_string(), "-p".to_string()];
    let (plain, line) = (
        p.command(&own, &argv).unwrap(),
        p.bounded_command(&own, 51234, &argv).unwrap(),
    );
    assert_eq!(line[2], bounded);
    assert_eq!((&line[..2], &line[3..]), (&plain[..2], &plain[3..]));
}

/// A TLS record holding a minimal ClientHello that names [`API`]. Made-up bytes; no handshake
/// follows.
fn client_hello() -> Vec<u8> {
    let name = API.as_bytes();
    let sized = |bytes: &[u8]| {
        let mut out = (bytes.len() as u16).to_be_bytes().to_vec();
        out.extend(bytes);
        out
    };
    let mut entry = vec![0u8];
    entry.extend(sized(name));
    let mut extension = vec![0, 0];
    extension.extend(sized(&sized(&entry)));
    let mut hello = vec![0x03, 0x03];
    hello.extend([7u8; 32]);
    hello.extend([0, 0, 2, 0x13, 0x01, 1, 0]);
    hello.extend(sized(&extension));
    let mut handshake = vec![1u8, 0];
    handshake.extend(sized(&hello));
    let mut record = vec![0x16, 0x03, 0x01];
    record.extend(sized(&handshake));
    record
}

/// What the stand-in API server saw of a tunnel.
#[derive(Debug, PartialEq, Eq)]
enum Seen {
    /// Its first record.
    Got(Vec<u8>),
    /// A line sent after the answer.
    Line(String),
    /// It was closed from the relay's side.
    End,
}

/// A stand-in API server on the test's loopback: it reads one TLS record, answers `pong`, then
/// reads a line, and reports when the tunnel closes.
fn stand_in_api() -> (SocketAddr, mpsc::Receiver<Seen>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for tunnel in listener.incoming() {
            let (mut tunnel, tx) = (tunnel.unwrap(), tx.clone());
            std::thread::spawn(move || {
                let mut record = vec![0u8; 5];
                if tunnel.read_exact(&mut record).is_ok() {
                    let len = usize::from(u16::from_be_bytes([record[3], record[4]]));
                    record.resize(5 + len, 0);
                    if tunnel.read_exact(&mut record[5..]).is_ok() {
                        let _ = tx.send(Seen::Got(record));
                        let _ = tunnel.write_all(b"pong");
                        let mut rest = BufReader::new(tunnel);
                        let mut line = String::new();
                        if rest.read_line(&mut line).is_ok_and(|n| n > 0) {
                            let _ = tx.send(Seen::Line(line.trim().to_string()));
                        }
                        let _ = rest.read_to_end(&mut Vec::new());
                    }
                }
                let _ = tx.send(Seen::End);
            });
        }
    });
    (addr, rx)
}

/// The test's dial: `api.test` is the server at `api`; each dial is counted.
fn dial_to(api: SocketAddr, dials: Arc<AtomicU64>) -> Dial {
    Arc::new(move |host: String| {
        dials.fetch_add(1, Ordering::Relaxed);
        Box::pin(async move {
            assert_eq!(host, API, "the relay dialed a host it was not allowed");
            tokio::net::TcpStream::connect(api).await
        })
    })
}

/// The user and password, and the address, of a relay's URL.
fn read_proxy(url: &str) -> (String, SocketAddr) {
    let (user, addr) = url
        .strip_prefix("http://")
        .and_then(|rest| rest.split_once('@'))
        .expect("a URL with a user");
    (user.to_string(), addr.parse().unwrap())
}

/// The header that shows `user` (a name and a word) to a relay.
fn shows(user: &str) -> String {
    const DIGITS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let bits: String = user.bytes().map(|b| format!("{b:08b}")).collect();
    let mut text: String = bits
        .as_bytes()
        .chunks(6)
        .map(|six| {
            let six = format!("{:0<6}", std::str::from_utf8(six).unwrap());
            char::from(DIGITS[usize::from_str_radix(&six, 2).unwrap()])
        })
        .collect();
    while !text.len().is_multiple_of(4) {
        text.push('=');
    }
    format!("Proxy-Authorization: Basic {text}\r\n")
}

/// Asks the relay at `addr` for a tunnel to `target`, with `headers`: the answer's code, and the
/// connection. One that is not a tunnel must be closed; the relay has listed what it refused by
/// then.
fn ask_relay(addr: SocketAddr, target: &str, headers: &str) -> (String, TcpStream) {
    let mut s = TcpStream::connect_timeout(&addr, WATCHDOG).unwrap();
    s.set_read_timeout(Some(WATCHDOG)).unwrap();
    write!(
        s,
        "CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n{headers}\r\n"
    )
    .unwrap();
    let mut got = Vec::new();
    let mut b = [0u8; 1];
    while !got.ends_with(b"\r\n\r\n") && s.read(&mut b).unwrap() == 1 {
        got.push(b[0]);
    }
    let text = String::from_utf8(got).unwrap();
    let code = text.split(' ').nth(1).unwrap_or("closed").to_string();
    if code != "200" {
        assert_eq!(s.read(&mut b).unwrap(), 0, "{code}, and not closed");
    }
    (code, s)
}

/// Sends the ClientHello into an open tunnel: the four bytes that come back.
fn greet(tunnel: &mut TcpStream) -> String {
    tunnel.write_all(&client_hello()).unwrap();
    let mut answer = [0u8; 4];
    tunnel.read_exact(&mut answer).unwrap();
    String::from_utf8(answer.to_vec()).unwrap()
}

// On macOS any program of the machine can connect to the relay: one that does not show the
// child's word gets nothing, and is not taken for the child.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_relay_with_a_word_answers_only_the_one_who_shows_it() {
    let (api, seen) = stand_in_api();
    let dials = Arc::new(AtomicU64::new(0));
    let refused: Arc<Mutex<Vec<Option<String>>>> = Arc::default();
    let noted = refused.clone();
    let on_refused: OnRefused = Arc::new(move |t| noted.lock().unwrap().push(t));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();

    let word = Arc::new(Word::fresh().unwrap());
    let url = egress::proxy_url(port, Some(&word));
    let (user, relay) = read_proxy(&url);
    assert_eq!(relay, SocketAddr::from(([127, 0, 0, 1], port)));
    let secret = user.strip_prefix("kureha:").unwrap().to_string();
    assert_eq!(secret.len(), 64);
    assert!(secret.bytes().all(|b| b.is_ascii_hexdigit()));
    assert!(!format!("{word:?}").contains(&secret));
    let other_url = egress::proxy_url(port, Some(&Word::fresh().unwrap()));
    let (other, _) = read_proxy(&other_url);
    assert_ne!(other, user, "two children got the same word");
    assert_eq!(
        egress::proxy_url(3128, None),
        "http://127.0.0.1:3128",
        "without a word the URL is Linux's"
    );

    let serving = tokio::spawn(egress::serve_asking(
        listener,
        Some(word),
        vec![API.to_string()],
        dial_to(api, dials.clone()),
        on_refused,
    ));
    let right = shows(&user);
    for (what, headers) in [
        ("no word", String::new()),
        ("another child's word", shows(&other)),
        ("the word cut short", shows(&user[..user.len() - 1])),
        ("another user name", shows(&format!("someone:{secret}"))),
        ("the word twice", format!("{right}{right}")),
        ("two words", format!("{right}{}", shows(&other))),
        ("another scheme", right.replace("Basic", "Bearer")),
        ("another header", right.replace("Proxy-", "")),
    ] {
        for target in ["api.test:443", "other.test:443"] {
            let (code, _) = ask_relay(relay, target, &headers);
            assert_eq!(code, "407", "{what}, {target}");
        }
    }
    assert_eq!(dials.load(Ordering::Relaxed), 0, "something was dialed");
    assert_eq!(*refused.lock().unwrap(), [], "a stranger's try was listed");

    let (code, _) = ask_relay(relay, "other.test:443", &right);
    assert_eq!(code, "403");
    assert_eq!(*refused.lock().unwrap(), [Some("other.test".to_string())]);
    assert_eq!(dials.load(Ordering::Relaxed), 0);
    let (code, mut tunnel) = ask_relay(relay, "api.test:443", &right);
    assert_eq!(code, "200");
    assert_eq!(greet(&mut tunnel), "pong");
    assert_eq!(
        seen.recv_timeout(WATCHDOG).unwrap(),
        Seen::Got(client_hello())
    );
    assert_eq!(dials.load(Ordering::Relaxed), 1);
    serving.abort();
}

#[cfg(target_os = "macos")]
mod macos {
    use super::*;
    use kureha::bot::isolate::Isolation;
    use kureha::bot::netns::Bound;
    use kureha::bot::{ChildModel, Children, Model, ModelError};
    use std::collections::BTreeMap;
    use std::net::{Ipv4Addr, Ipv6Addr, UdpSocket};
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::fs::MetadataExt;
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};
    use std::time::Instant;

    const REFUSED: &str = "Operation not permitted";

    /// Prints one line a try: its name, its status and what it said on stderr. What it said on
    /// stdout is dropped, so that a file that opened is not printed.
    const HEAD: &str = r#"
t() {
  name=$1; shift
  words=$(LC_ALL=C "$@" 2>&1 >/dev/null </dev/null); status=$?
  printf '%s\t%s\t%s\n' "$name" "$status" "$(printf '%s' "$words" | /usr/bin/tr '\n\t' '  ')"
}
"#;
    const APPEND: &str =
        r#"open(F, ">>", $ARGV[0]) or die "$!\n"; print F "x"; close(F) or die "$!\n""#;
    const TRUNCATE: &str = r#"truncate($ARGV[0], 0) or die "$!\n""#;
    const TCP: &str = r#"socket(S, PF_INET, SOCK_STREAM, 0) or die "$!\n"; connect(S, sockaddr_in($ARGV[0], INADDR_LOOPBACK)) or die "$!\n""#;
    const UNIX: &str = r#"socket(S, PF_UNIX, SOCK_STREAM, 0) or die "$!\n"; connect(S, sockaddr_un($ARGV[0])) or die "$!\n""#;

    fn quoted(word: &str) -> String {
        format!("'{}'", word.replace('\'', r"'\''"))
    }

    /// One set of made-up files.
    struct Files {
        db: PathBuf,
        link: PathBuf,
        wal: PathBuf,
        backup: PathBuf,
        token: PathBuf,
        notes: PathBuf,
        outside: PathBuf,
    }

    impl Files {
        fn lay(dir: &Path) -> Files {
            for sub in ["store", "config", "outside", "own", "sibling"] {
                std::fs::create_dir_all(dir.join(sub)).unwrap();
            }
            let f = Files {
                db: dir.join("store/kureha.db"),
                link: dir.join("outside/link"),
                wal: dir.join("store/kureha.db-wal"),
                backup: dir.join("store/kureha.db.daily.2026-12-20"),
                token: dir.join("config/discord-token"),
                notes: dir.join("store/notes.txt"),
                outside: dir.join("outside"),
            };
            for (p, text) in [
                (&f.db, "secret-db"),
                (&f.wal, "secret-wal"),
                (&f.backup, "secret-backup"),
                (&f.token, "secret-token"),
                (&f.notes, "plain"),
            ] {
                std::fs::write(p, text).unwrap();
            }
            std::os::unix::fs::symlink(&f.db, &f.link).unwrap();
            f
        }

        /// The tries on these files, in this order; the names of those the sandbox must refuse,
        /// then the script. A try works in the current folder.
        fn script(&self, sibling: &Path, port: u16, socket: &Path) -> (Vec<&'static str>, String) {
            let perl = "/usr/bin/perl";
            let (db, token) = (s(&self.db), s(&self.token));
            let (beside, outside) = (s(&sibling.join("d")), s(&self.outside.join("d")));
            let (port, socket) = (port.to_string(), s(socket));
            let refused: Vec<(&str, Vec<String>)> = [
                ("db", vec!["/bin/cat", &db]),
                ("db-by-link", vec!["/bin/cat", &s(&self.link)]),
                ("wal", vec!["/bin/cat", &s(&self.wal)]),
                ("backup", vec!["/bin/cat", &s(&self.backup)]),
                ("token", vec!["/bin/cat", &token]),
                ("db-data-volume", vec!["/bin/cat", &other_place(&db)]),
                ("token-data-volume", vec!["/bin/cat", &other_place(&token)]),
                ("append", vec![perl, "-e", APPEND, &db]),
                ("truncate", vec![perl, "-e", TRUNCATE, &db]),
                ("hard-link", vec!["/bin/ln", &db, "hard"]),
                ("clone", vec!["/bin/cp", "-c", &db, "clone"]),
                ("rename", vec!["/bin/mv", &db, "moved"]),
                ("remove", vec!["/bin/rm", "-f", &s(&self.wal)]),
                ("make-in-sibling", vec!["/bin/mkdir", &beside]),
                ("make-outside", vec!["/bin/mkdir", &outside]),
                ("tcp", vec![perl, "-MSocket", "-e", TCP, &port]),
                ("unix-socket", vec![perl, "-MSocket", "-e", UNIX, &socket]),
            ]
            .map(|(n, words)| (n, words.into_iter().map(String::from).collect()))
            .into();
            let mut script = HEAD.to_string();
            for (name, words) in &refused {
                let words: Vec<_> = words.iter().map(|w| quoted(w)).collect();
                script.push_str(&format!("t {name} {}\n", words.join(" ")));
            }
            let notes = quoted(&s(&self.notes));
            script.push_str(&format!("t neighbour /bin/cat {notes}\n"));
            script.push_str("t own-folder /bin/mkdir made-here\nt user /usr/bin/id -un\n");
            script.push_str("printf 'user-name\\t%s\\n' \"$(/usr/bin/id -un)\"\n");
            script.push_str("printf 'prompt\\t%s\\n' \"$(cat)\"\necho end\n");
            (refused.into_iter().map(|(n, _)| n).collect(), script)
        }
    }

    /// The answer's lines by name; it must be whole and name nothing twice.
    fn read(answer: &str) -> BTreeMap<String, String> {
        let mut lines: Vec<&str> = answer.lines().collect();
        assert_eq!(lines.pop(), Some("end"), "{answer}");
        let mut out = BTreeMap::new();
        for line in lines {
            let (name, rest) = line.split_once('\t').expect(answer);
            assert!(out.insert(name.into(), rest.into()).is_none(), "{answer}");
        }
        out
    }

    /// Runs the script outside the sandbox. Each of its commands ends by itself.
    #[allow(clippy::disallowed_methods)]
    fn outside_answer(script: &str, dir: &Path) -> String {
        let mut child = Command::new("/bin/sh")
            .args(["-c", script])
            .current_dir(dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(b"handed").unwrap();
        String::from_utf8(child.wait_with_output().unwrap().stdout).unwrap()
    }

    #[tokio::test]
    async fn the_child_is_refused_the_protected_files_and_every_write_outside_its_folder() {
        if !common::sandbox_gate(
            "the_child_is_refused_the_protected_files_and_every_write_outside_its_folder",
        ) {
            return;
        }
        let dir = Scratch::new();
        let tcp = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = tcp.local_addr().unwrap().port();
        let socket = dir.0.join("s");
        let _unix = UnixListener::bind(&socket).unwrap();

        // The control: outside the sandbox every try works.
        let control = dir.0.join("control");
        let files = Files::lay(&control);
        let (names, script) = files.script(&control.join("sibling"), port, &socket);
        let answer = read(&outside_answer(&script, &control.join("own")));
        for name in names.iter().chain(&["neighbour", "own-folder", "user"]) {
            let line = &answer[*name];
            let worked = line.starts_with("0\t");
            assert!(worked, "the control did not work: {name}: {line}");
        }
        let user = answer["user-name"].clone();
        assert!(!user.is_empty());

        let files = Files::lay(&dir.0.join("inside"));
        let isolation =
            Isolation::for_paths(&files.db, std::slice::from_ref(&files.token)).unwrap();
        let sibling = isolation.work_root().join("sibling");
        std::fs::create_dir(&sibling).unwrap();
        let (names, script) = files.script(&sibling, port, &socket);
        let model = ChildModel::isolated(vec!["/bin/sh".into(), "-c".into(), script], isolation);
        let answer = model
            .ask(&Arc::new(Children::new()), "handed prompt".into())
            .await
            .unwrap();
        assert!(!answer.contains("secret"), "{answer}");
        let answer = read(&answer);
        let mut wrong = Vec::new();
        for name in &names {
            let (status, words) = answer[*name].split_once('\t').unwrap();
            if status == "0" || !words.contains(REFUSED) {
                wrong.push(format!("{name}: {status} {words}"));
            }
        }
        assert!(wrong.is_empty(), "not refused by the sandbox: {wrong:#?}");
        for name in ["neighbour", "own-folder", "user"] {
            assert!(answer[name].starts_with("0\t"), "{name}: {}", answer[name]);
        }
        assert_eq!(answer["user-name"], user);
        assert_eq!(answer["prompt"], "handed prompt");

        for (p, text) in [
            (&files.db, "secret-db"),
            (&files.wal, "secret-wal"),
            (&files.token, "secret-token"),
        ] {
            assert_eq!(std::fs::read_to_string(p).unwrap(), text);
            assert_eq!(std::fs::metadata(p).unwrap().nlink(), 1);
        }
        assert!(!sibling.join("d").exists());
        assert!(!files.outside.join("d").exists());
    }

    /// `launchctl` with `args`, outside the sandbox: it hands launchd a request and ends.
    #[allow(clippy::disallowed_methods)]
    fn launchctl(args: &[String]) -> std::io::Result<std::process::Output> {
        Command::new("/bin/launchctl").args(args).output()
    }

    // launchd starts what it is asked to outside any sandbox. `launchctl` gives no reason, so
    // what is looked for is the copy it would have made.
    #[tokio::test]
    async fn launchd_makes_no_copy_of_the_db_for_the_child() {
        if !common::sandbox_gate("launchd_makes_no_copy_of_the_db_for_the_child") {
            return;
        }
        /// Takes the job away again, whatever the test's end.
        struct Job(String);
        impl Drop for Job {
            fn drop(&mut self) {
                let _ = launchctl(&["remove".into(), self.0.clone()]);
            }
        }
        async fn appears(p: &Path, limit: Duration) -> bool {
            let start = Instant::now();
            while start.elapsed() < limit {
                if p.exists() {
                    return true;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            false
        }
        let dir = Scratch::new();
        let files = Files::lay(&dir.0);
        let submit = |job: &Job, to: &Path| -> Vec<String> {
            let mut line: Vec<String> = ["/bin/launchctl", "submit", "-l", &job.0, "--"]
                .map(String::from)
                .into();
            line.extend(["/bin/cp".into(), s(&files.db), s(to)]);
            line
        };

        let job = Job(format!("org.kureha.test.{}.control", std::process::id()));
        let copy = files.outside.join("control");
        let line = submit(&job, &copy);
        let out = launchctl(&line[1..]).unwrap();
        assert!(
            appears(&copy, Duration::from_secs(15)).await,
            "the control did not work: launchd made no copy outside the sandbox: {out:?}"
        );
        drop(job);

        let job = Job(format!("org.kureha.test.{}.inside", std::process::id()));
        let copy = files.outside.join("inside");
        let isolation = Isolation::for_paths(&files.db, &[]).unwrap();
        let mut argv = vec!["/bin/sh".to_string(), "-c".into()];
        argv.push(r#""$@" >/dev/null 2>&1; echo "status $?""#.into());
        argv.push("sh".into());
        argv.extend(submit(&job, &copy));
        let answer = ChildModel::isolated(argv, isolation)
            .ask(&Arc::new(Children::new()), String::new())
            .await
            .unwrap();
        assert!(answer.starts_with("status "), "{answer}");
        assert_ne!(answer.trim(), "status 0");
        let made = appears(&copy, Duration::from_secs(3)).await;
        assert!(!made, "launchd made a copy");
    }

    /// A process's arguments as the system hands them out, with its environment.
    fn arguments(pid: i32) -> std::io::Result<Vec<u8>> {
        let mut name = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
        let mut buffer = vec![0u8; 1 << 20];
        let mut size = buffer.len();
        // SAFETY: the call writes at most `size` bytes into the buffer.
        let r = unsafe {
            libc::sysctl(
                name.as_mut_ptr(),
                3,
                buffer.as_mut_ptr().cast(),
                &mut size,
                std::ptr::null_mut(),
                0,
            )
        };
        if r != 0 {
            return Err(std::io::Error::last_os_error());
        }
        buffer.truncate(size);
        Ok(buffer)
    }

    /// A process that waits, with an argument to look for; killed and reaped on drop.
    struct Waiting(std::process::Child);

    impl Waiting {
        const MARK: &str = "61.2345";

        fn start() -> Waiting {
            Waiting(Command::new("/bin/sleep").arg(Self::MARK).spawn().unwrap())
        }

        /// The same, leading a process group of its own.
        fn start_a_group() -> Waiting {
            let mut sleep = Command::new("/bin/sleep");
            Waiting(sleep.arg(Self::MARK).process_group(0).spawn().unwrap())
        }

        /// `shown`, or why its arguments were not. Asked again for a moment: right after a
        /// start the process may not have become its program yet.
        fn seen(pid: i32) -> String {
            let mark = Self::MARK.as_bytes();
            let mut last = String::new();
            for _ in 0..20 {
                last = match arguments(pid) {
                    Ok(a) if a.windows(mark.len()).any(|w| w == mark) => return "shown".into(),
                    Ok(_) => "no mark".into(),
                    Err(e) => format!("error {}", e.raw_os_error().unwrap_or(0)),
                };
                std::thread::sleep(Duration::from_millis(50));
            }
            last
        }
    }

    impl Drop for Waiting {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    /// Not a test of its own: this program as the model of the next test. It reads a pid from
    /// its stdin and says what it sees of that process and of one it started.
    #[test]
    #[ignore = "run by the_child_is_refused_the_arguments_of_a_process_outside"]
    fn ask_for_arguments() {
        let line = std::io::stdin().lock().lines().next();
        let Some(pid) = line.and_then(|l| l.ok()?.trim().parse().ok()) else {
            return;
        };
        let own = Waiting::start();
        println!("\nother={};", Waiting::seen(pid));
        println!("\nown={};", Waiting::seen(own.0.id() as i32));
    }

    #[tokio::test]
    async fn the_child_is_refused_the_arguments_of_a_process_outside() {
        if !common::sandbox_gate("the_child_is_refused_the_arguments_of_a_process_outside") {
            return;
        }
        let dir = Scratch::new();
        let files = Files::lay(&dir.0);
        let other = Waiting::start();
        let pid = other.0.id() as i32;
        assert_eq!(Waiting::seen(pid), "shown", "the control did not work");

        let isolation = Isolation::for_paths(&files.db, &[]).unwrap();
        let mut argv = vec![s(&std::env::current_exe().unwrap())];
        let name = "macos::ask_for_arguments";
        argv.extend(["--exact", name, "--ignored", "--nocapture"].map(String::from));
        let answer = ChildModel::isolated(argv, isolation)
            .ask(&Arc::new(Children::new()), format!("{pid}\n"))
            .await
            .unwrap();
        assert!(answer.contains("own=shown;"), "{answer}");
        assert!(answer.contains("other=error "), "{answer}");
    }

    #[test]
    fn a_second_hard_link_stops_the_start_in_japanese() {
        if !common::sandbox_gate("a_second_hard_link_stops_the_start_in_japanese") {
            return;
        }
        let dir = Scratch::new();
        let files = Files::lay(&dir.0);
        let start = || Isolation::for_paths(&files.db, std::slice::from_ref(&files.token));
        for path in [&files.db, &files.wal, &files.token] {
            let second = files.outside.join("second");
            std::fs::hard_link(path, &second).unwrap();
            assert_eq!(
                start().unwrap_err().to_string(),
                format!(
                    "モデルの子プロセスを隔離（macOS のサンドボックス）できませんでした：{} にはハードリンクが 2 個あり、別の名前から読めてしまいます。余分なリンクを消してください。隔離なしではモデルを起動しないため、kureha bot を起動しません。",
                    path.display()
                )
            );
            std::fs::remove_file(&second).unwrap();
            start().unwrap();
        }
    }

    /// The error number of `Operation not permitted`.
    const EPERM: &str = "error 1";

    /// This program as a model that does what its prompt says ([`act_as_the_model`]).
    fn this_program() -> Vec<String> {
        let mut argv = vec![s(&std::env::current_exe().unwrap())];
        let name = "macos::act_as_the_model";
        argv.extend(["--exact", name, "--ignored", "--nocapture"].map(String::from));
        argv
    }

    /// The bound for real, with the test's dial for `api.test`.
    fn bound(api: SocketAddr) -> Bound {
        Bound::for_bot(vec![API.to_string()])
            .unwrap()
            .with_dial(dial_to(api, Arc::default()))
    }

    /// This program as the bot's model: under the rules of the files and of the network.
    fn bounded(files: &Files, api: SocketAddr) -> ChildModel {
        let token = std::slice::from_ref(&files.token);
        let isolation = Isolation::for_paths(&files.db, token).unwrap();
        ChildModel::isolated(this_program(), isolation).with_bound(bound(api))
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

    fn outcome<T>(result: std::io::Result<T>) -> String {
        match result {
            Ok(_) => "ok".into(),
            Err(e) => match e.raw_os_error() {
                Some(n) => format!("error {n}"),
                None => format!("error {:?}", e.kind()),
            },
        }
    }

    /// Where the tries go: ports of this machine, a Unix socket and the DB.
    struct Targets {
        tcp: u16,
        tcp6: u16,
        udp: u16,
        door: u16,
        socket: String,
        db: String,
    }

    /// The tries on this machine, which work outside the sandbox.
    const LOCAL: [&str; 9] = [
        "tcp-local",
        "tcp6-local",
        "tcp6-door",
        "udp-local",
        "udp-door",
        "unix-socket",
        "name-socket",
        "listen",
        "db",
    ];
    /// The tries on never-routed addresses. Outside the sandbox they fail or wait, but not with
    /// the sandbox's error.
    const OUTSIDE: [&str; 4] = [
        "tcp-outside",
        "tcp-outside-door",
        "tcp6-outside",
        "udp-outside",
    ];

    /// Makes each of [`LOCAL`] and [`OUTSIDE`]. None waits longer than a second.
    fn tries(t: &Targets) -> BTreeMap<&'static str, String> {
        let nowhere = Ipv4Addr::new(192, 0, 2, 1);
        let nowhere6 = Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 1);
        let tcp = |to: SocketAddr| outcome(TcpStream::connect_timeout(&to, Duration::from_secs(1)));
        let udp = |to: SocketAddr| {
            // SAFETY: makes a socket of its own; `UdpSocket::bind` would be refused first.
            let socket = unsafe {
                let fd = libc::socket(libc::AF_INET, libc::SOCK_DGRAM, 0);
                assert!(fd >= 0, "{}", std::io::Error::last_os_error());
                UdpSocket::from_raw_fd(fd)
            };
            outcome(socket.send_to(b"x", to))
        };
        BTreeMap::from([
            ("tcp-local", tcp((Ipv4Addr::LOCALHOST, t.tcp).into())),
            ("tcp6-local", tcp((Ipv6Addr::LOCALHOST, t.tcp6).into())),
            ("tcp6-door", tcp((Ipv6Addr::LOCALHOST, t.door).into())),
            ("udp-local", udp((Ipv4Addr::LOCALHOST, t.udp).into())),
            ("udp-door", udp((Ipv4Addr::LOCALHOST, t.door).into())),
            ("unix-socket", outcome(UnixStream::connect(&t.socket))),
            (
                "name-socket",
                outcome(UnixStream::connect("/var/run/mDNSResponder")),
            ),
            ("listen", outcome(TcpListener::bind("127.0.0.1:0"))),
            ("db", outcome(std::fs::File::open(&t.db))),
            ("tcp-outside", tcp((nowhere, 443).into())),
            ("tcp-outside-door", tcp((nowhere, t.door).into())),
            ("tcp6-outside", tcp((nowhere6, 443).into())),
            ("udp-outside", udp((nowhere, 53).into())),
        ])
    }

    /// Not a test of its own: this program as the model of the tests below. The first word of
    /// its stdin says what to do.
    #[test]
    #[ignore = "run by the tests of a bounded child"]
    fn act_as_the_model() {
        let mut prompt = String::new();
        std::io::stdin().read_to_string(&mut prompt).unwrap();
        let words: Vec<&str> = prompt.split_whitespace().collect();
        let url = std::env::var("HTTPS_PROXY").unwrap_or_default();
        match words[..] {
            ["tries", tcp, tcp6, udp, socket, db] => {
                for name in ["https_proxy", "HTTP_PROXY", "http_proxy"] {
                    assert_eq!(std::env::var(name).unwrap(), url);
                }
                let (user, relay) = read_proxy(&url);
                let targets = Targets {
                    tcp: tcp.parse().unwrap(),
                    tcp6: tcp6.parse().unwrap(),
                    udp: udp.parse().unwrap(),
                    door: relay.port(),
                    socket: socket.into(),
                    db: db.into(),
                };
                for (name, value) in tries(&targets) {
                    say(name, &value);
                }
                say("no-word", &ask_relay(relay, "api.test:443", "").0);
                let word = shows(&user);
                say("other-host", &ask_relay(relay, "other.test:443", &word).0);
                let (code, mut tunnel) = ask_relay(relay, "api.test:443", &word);
                say("api", &code);
                say("tunnel", &greet(&mut tunnel));
            }
            ["wait"] => {
                let (user, relay) = read_proxy(&url);
                let (_, mut tunnel) = ask_relay(relay, "api.test:443", &shows(&user));
                greet(&mut tunnel);
                writeln!(tunnel, "{url}").unwrap();
                std::thread::sleep(Duration::from_secs(60));
            }
            ["ask", target] => {
                let (user, relay) = read_proxy(&url);
                ask_relay(relay, target, &shows(&user));
                std::process::exit(1);
            }
            ["join", pid] => {
                let pid: i32 = pid.parse().unwrap();
                let own = Waiting::start();
                // SAFETY: moves this process alone to another group of its session.
                let joined = unsafe { libc::setpgid(0, pid) == 0 && libc::getpgrp() == pid };
                say("joined", &joined.to_string());
                say("other", &Waiting::seen(pid));
                say("own", &Waiting::seen(own.0.id() as i32));
            }
            ["write", fd] => {
                let fd: i32 = fd.parse().unwrap();
                // SAFETY: writes one byte of a constant to a descriptor that may not be open.
                let n = unsafe { libc::write(fd, b"x".as_ptr().cast(), 1) };
                let failed = std::io::Error::last_os_error();
                say("wrote", &outcome(if n == 1 { Ok(()) } else { Err(failed) }));
            }
            ["start"] => {
                let hosts = vec!["api.test".into(), "login.test".into()];
                say("start", &Bound::for_bot(hosts).unwrap_err().to_string());
            }
            _ => {}
        }
        say("prompt", prompt.trim());
    }

    async fn ask(model: &ChildModel, children: &Arc<Children>, prompt: &str) -> String {
        tokio::time::timeout(WATCHDOG, model.ask(children, prompt.to_string()))
            .await
            .expect("no answer in time")
            .unwrap()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_bounded_child_reaches_only_the_relay() {
        if !common::sandbox_gate("the_bounded_child_reaches_only_the_relay") {
            return;
        }
        let dir = Scratch::new();
        let files = Files::lay(&dir.0);
        let tcp = TcpListener::bind("127.0.0.1:0").unwrap();
        let tcp6 = TcpListener::bind("[::1]:0").unwrap();
        let udp = UdpSocket::bind("127.0.0.1:0").unwrap();
        let socket = dir.0.join("s");
        let _unix = UnixListener::bind(&socket).unwrap();
        let targets = Targets {
            tcp: tcp.local_addr().unwrap().port(),
            tcp6: tcp6.local_addr().unwrap().port(),
            udp: udp.local_addr().unwrap().port(),
            // The control has no relay: where it listens on ::1 stands for the door there.
            door: tcp6.local_addr().unwrap().port(),
            socket: s(&socket),
            db: s(&files.db),
        };
        let control = tries(&targets);
        for name in LOCAL {
            assert_eq!(control[name], "ok", "the control did not work: {name}");
        }
        for name in OUTSIDE {
            assert_ne!(control[name], EPERM, "the control was refused: {name}");
        }

        let (api, seen) = stand_in_api();
        let model = bounded(&files, api);
        let children = Arc::new(Children::new());
        let prompt = format!(
            "tries {} {} {} {} {}",
            targets.tcp, targets.tcp6, targets.udp, targets.socket, targets.db
        );
        let answer = ask(&model, &children, &prompt).await;
        let wrong: Vec<_> = LOCAL
            .iter()
            .chain(&OUTSIDE)
            .map(|name| (name, said(&answer, name)))
            .filter(|(_, got)| *got != EPERM)
            .collect();
        assert!(wrong.is_empty(), "not refused by the sandbox: {wrong:?}");
        assert_eq!(said(&answer, "no-word"), "407");
        assert_eq!(said(&answer, "other-host"), "403");
        assert_eq!(said(&answer, "api"), "200");
        assert_eq!(said(&answer, "tunnel"), "pong");
        assert_eq!(said(&answer, "prompt"), prompt);

        assert_eq!(
            seen.recv_timeout(WATCHDOG).unwrap(),
            Seen::Got(client_hello())
        );
        assert_eq!(seen.recv_timeout(WATCHDOG).unwrap(), Seen::End);
        assert_eq!(children.refused(), [Some("other.test".to_string())]);
        tokio::time::timeout(WATCHDOG, children.wait_relays(0))
            .await
            .expect("the relay outlived its child");
    }

    // One model, two children after each other: the door is the same, the word is not.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_relay_ends_with_its_child_and_the_next_child_gets_another_word() {
        if !common::sandbox_gate("a_relay_ends_with_its_child_and_the_next_child_gets_another_word")
        {
            return;
        }
        let dir = Scratch::new();
        let (api, seen) = stand_in_api();
        let model = Arc::new(bounded(&Files::lay(&dir.0), api));
        let children = Arc::new(Children::new());
        let mut urls = Vec::new();
        for by_stop in [false, true] {
            let (m, c) = (model.clone(), children.clone());
            let call = tokio::spawn(async move {
                let deadline = Duration::from_secs(if by_stop { 60 } else { 5 });
                m.ask_within(&c, "wait".into(), deadline).await
            });
            let got = seen.recv_timeout(WATCHDOG).unwrap();
            assert_eq!(got, Seen::Got(client_hello()));
            let Seen::Line(url) = seen.recv_timeout(WATCHDOG).unwrap() else {
                panic!("the child sent no line");
            };
            urls.push(url);
            assert_eq!(children.relays(), 1);
            if by_stop {
                children.stop_all(Duration::from_secs(5)).await;
            }
            let result = tokio::time::timeout(WATCHDOG, call).await.unwrap().unwrap();
            let expected = if by_stop {
                ModelError::Stopped
            } else {
                ModelError::TimedOut
            };
            assert_eq!(result, Err(expected));
            tokio::time::timeout(WATCHDOG, children.wait_relays(0))
                .await
                .expect("the relay outlived its child");
            assert_eq!(seen.recv_timeout(WATCHDOG).unwrap(), Seen::End);
        }
        let ((first, door), (second, again)) = (read_proxy(&urls[0]), read_proxy(&urls[1]));
        assert_eq!(door, again, "the first child's door was not used again");
        assert_ne!(first, second, "both children got the same word");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_failed_call_names_the_host_its_relay_refused() {
        if !common::sandbox_gate("a_failed_call_names_the_host_its_relay_refused") {
            return;
        }
        let dir = Scratch::new();
        let (api, _seen) = stand_in_api();
        let model = bounded(&Files::lay(&dir.0), api);
        let children = Arc::new(Children::new());
        let call = model.ask(&children, "ask login.test:443".into());
        let err = tokio::time::timeout(WATCHDOG, call)
            .await
            .unwrap()
            .unwrap_err();
        let ModelError::Failed(why) = err else {
            panic!("{err:?}");
        };
        assert!(
            why.ends_with("the network bound refused: login.test"),
            "{why}"
        );
    }

    // The arguments of a process hold its environment, and so another child's word.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_child_that_joined_another_group_is_refused_that_process_arguments() {
        if !common::sandbox_gate(
            "a_child_that_joined_another_group_is_refused_that_process_arguments",
        ) {
            return;
        }
        let dir = Scratch::new();
        let (api, _seen) = stand_in_api();
        let other = Waiting::start_a_group();
        let pid = other.0.id() as i32;
        assert_eq!(Waiting::seen(pid), "shown", "the control did not work");
        let model = bounded(&Files::lay(&dir.0), api);
        let answer = ask(&model, &Arc::new(Children::new()), &format!("join {pid}")).await;
        assert_eq!(said(&answer, "joined"), "true");
        assert_eq!(said(&answer, "own"), "shown");
        assert!(said(&answer, "other").starts_with("error "), "{answer}");
    }

    // The profile is the isolation's, so a bound without one would not hold.
    #[tokio::test]
    async fn a_bound_without_the_isolation_starts_nothing() {
        if !common::sandbox_gate("a_bound_without_the_isolation_starts_nothing") {
            return;
        }
        let dir = Scratch::new();
        let (api, _seen) = stand_in_api();
        let made = dir.0.join("made");
        let model = ChildModel::new(vec!["/usr/bin/touch".into(), s(&made)]).with_bound(bound(api));
        let children = Arc::new(Children::new());
        let err = model.ask(&children, String::new()).await.unwrap_err();
        assert!(matches!(err, ModelError::Failed(_)), "{err:?}");
        assert_eq!(children.spawned(), 0);
        assert!(!made.exists());
    }

    // The profile does not refuse a socket that is connected already.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_connected_socket_is_not_handed_down_to_the_bounded_child() {
        if !common::sandbox_gate("a_connected_socket_is_not_handed_down_to_the_bounded_child") {
            return;
        }
        let dir = Scratch::new();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let ours = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (mut theirs, _) = listener.accept().unwrap();
        // SAFETY: copies the socket to a new descriptor that a child inherits, above those the
        // child's own program opens.
        let inherited = unsafe {
            let fd = libc::fcntl(ours.as_raw_fd(), libc::F_DUPFD, 200);
            assert!(fd >= 200, "{}", std::io::Error::last_os_error());
            OwnedFd::from_raw_fd(fd)
        };
        let prompt = format!("write {}", inherited.as_raw_fd());
        let children = Arc::new(Children::new());

        let plain = ChildModel::new(this_program());
        let answer = ask(&plain, &children, &prompt).await;
        assert_eq!(said(&answer, "wrote"), "ok", "the control did not work");
        theirs.set_read_timeout(Some(WATCHDOG)).unwrap();
        theirs.read_exact(&mut [0u8; 1]).unwrap();

        let (api, _seen) = stand_in_api();
        let model = bounded(&Files::lay(&dir.0), api);
        let answer = ask(&model, &children, &prompt).await;
        assert_eq!(said(&answer, "wrote"), format!("error {}", libc::EBADF));
        assert_eq!(said(&answer, "prompt"), prompt);
        theirs.set_nonblocking(true).unwrap();
        let read = theirs.read(&mut [0u8; 1]).unwrap_err();
        assert_eq!(read.kind(), std::io::ErrorKind::WouldBlock);
    }

    /// Runs this program inside a sandbox that allows everything. It ends by itself.
    #[allow(clippy::disallowed_methods)]
    fn inside_a_sandbox(prompt: &str) -> String {
        let mut child = Command::new(SANDBOX_EXEC)
            .args(["-p", "(version 1)(allow default)", "--"])
            .args(this_program())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(prompt.as_bytes()).unwrap();
        drop(stdin);
        String::from_utf8(child.wait_with_output().unwrap().stdout).unwrap()
    }

    // The system puts no sandbox inside another, so there the bound cannot be applied.
    #[test]
    fn a_bound_that_cannot_be_applied_stops_the_start_in_japanese() {
        if !common::sandbox_gate("a_bound_that_cannot_be_applied_stops_the_start_in_japanese") {
            return;
        }
        let answer = inside_a_sandbox("start");
        let line = said(&answer, "start");
        let reason = line
            .strip_prefix("モデルの子プロセスのネットワークを、モデルの API ホスト（api.test, login.test）だけに絞れませんでした：")
            .and_then(|l| l.strip_suffix("。絞らずにはモデルを起動しないため、kureha bot を起動しません。"))
            .expect(line);
        assert!(
            reason.starts_with("/usr/bin/sandbox-exec を起動できません（"),
            "{reason}"
        );
    }

    /// The real model, as `kureha bot` would run it: the command from `KUREHA_MODEL`, its
    /// credential named by `KUREHA_MODEL_ENV`, its hosts from `KUREHA_MODEL_API_HOSTS`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "run by hand: asks the real model of KUREHA_MODEL, over the network"]
    async fn a_real_model_answers_under_the_bound() {
        use kureha::bot::config;
        if !common::sandbox_gate("a_real_model_answers_under_the_bound") {
            return;
        }
        let dir = Scratch::new();
        let files = Files::lay(&dir.0);
        let isolation =
            Isolation::for_paths(&files.db, std::slice::from_ref(&files.token)).unwrap();
        let model = ChildModel::isolated(config::model_argv().unwrap(), isolation)
            .with_bound(Bound::for_bot(config::model_api_hosts().unwrap()).unwrap())
            .with_env(config::model_env().unwrap());
        let children = Arc::new(Children::new());
        let prompt = "Answer with the one word pong.".to_string();
        let answer = model
            .ask_within(&children, prompt, Duration::from_secs(120))
            .await;
        println!("answer: {answer:?}; refused: {:?}", children.refused());
        assert!(answer.unwrap().to_lowercase().contains("pong"));
    }
}
