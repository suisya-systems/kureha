//! The model child's network bound on macOS (kureha#221). macOS has no network namespace, so the
//! bot listens on its own loopback, at a port the system picks (the child's door), and the one
//! network rule of the child's sandbox profile (`seatbelt.rs`) lets it reach that port alone. The
//! bot's relay answers there (`egress.rs`) and passes only a TLS tunnel to the model provider's
//! API host. Every other address is refused by the system, by TCP and UDP, and so are listening
//! and every Unix socket by path, the system's name lookup with them.
//!
//! Any program of the machine can connect to the door, so the relay asks for a word that only
//! the child was given, new for each child. A door stays open until the bot ends and is lent to
//! one child after another: what a child left behind never finds another program's service there.
//!
//! At startup a throwaway child under the same profile text, with a real door, must be refused
//! each address the bound is to refuse, with the system's own error for a refusal, and must reach
//! the bot at the door. Otherwise the bot does not start.
//!
//! What this does not cover:
//! - **the door's port on the machine's own addresses.** The profile's `localhost` means those
//!   too, and there is no narrower word. A program that listens on one of them at exactly the
//!   door's port can be reached by the child. Holding the port there too would not close it: a
//!   program that asks to share the address takes it all the same (measured on macOS 26.7.5,
//!   Intel, 2026-12-22). On Linux there is no such gap;
//! - a program of the person's own account outside any sandbox can read the child's environment,
//!   and so the word. It gains only what it has: a way to the API host;
//! - any program of the machine can hold the relay's places without the word, up to 10 s each. A
//!   model call then fails or is late;
//! - after the bot ended its ports are free, and a program a child left behind could reach
//!   whoever listens there next;
//! - `com.apple.system.opendirectoryd.libinfo`, the one system service the profile grants: on a
//!   Mac joined to a directory server, a made-up user name may be asked of that server;
//! - what the child asks of the API host inside the TLS tunnel, as on Linux.

use super::egress::{self, Dial, Word};
use super::isolate::answer_of;
use super::seatbelt;
use super::workroot::{PREPARE_DEADLINE, WorkRoot, within};
use crate::Error;

use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::UnixListener;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The line startup prints when the bound cannot be applied, in the person's language
/// (Japanese). `{hosts}` are the allowed hosts, `{reason}` what failed.
const CANNOT_BOUND: &str = "モデルの子プロセスのネットワークを、モデルの API ホスト（{hosts}）だけに絞れませんでした：{reason}。絞らずにはモデルを起動しないため、kureha bot を起動しません。";
const NO_LISTENER: &str = "bot の中継の受け口を作れませんでした（{error}）";
const LEAKED: &str = "絞った試しの子プロセスが、サンドボックスに断られるはずの {what} で断られませんでした（エラー番号 {error}）";
const NO_CHANNEL: &str = "絞った試しの子プロセスから bot の中継へつながりませんでした";
const ODD_ANSWER: &str = "絞った試しの子プロセスの答えを読めませんでした";

/// How long the bot waits for the proof's byte at the door, after its child ended.
const BYTE_DEADLINE: Duration = Duration::from_secs(1);

/// The proof's child: one line a try, its name and its error number (0: it was not refused).
/// Nothing waits but the connect to the door. Arguments: the door's port, another port of
/// 127.0.0.1 and a Unix socket the bot listens on.
const PROOF: &str = r#"
use strict; use Socket qw(:all); use Fcntl;
$| = 1;
my ($door, $other, $unix) = @ARGV;
sub in4 { pack_sockaddr_in($_[1], inet_aton($_[0])) }
sub in6 { pack_sockaddr_in6($_[1], inet_pton(AF_INET6, $_[0])) }
sub shown { my ($name, $ok) = @_; my $e = $! + 0; print "$name ", ($ok ? 0 : $e), "\n" }
sub tcp { my ($name, $family, $to) = @_;
  my $s; shown($name, socket($s, $family, SOCK_STREAM, 0) && fcntl($s, F_SETFL, O_NONBLOCK) && connect($s, $to)) }
sub udp { my ($name, $to) = @_;
  my $s; shown($name, socket($s, PF_INET, SOCK_DGRAM, 0) && fcntl($s, F_SETFL, O_NONBLOCK) && defined(send($s, "x", 0, $to))) }
tcp("tcp-outside", PF_INET, in4("192.0.2.1", 443));
tcp("tcp-outside-door", PF_INET, in4("192.0.2.1", $door));
tcp("tcp6-outside", PF_INET6, in6("2001:db8::1", 443));
udp("udp-outside", in4("192.0.2.1", 53));
udp("udp-door", in4("127.0.0.1", $door));
tcp("tcp-other", PF_INET, in4("127.0.0.1", $other));
tcp("tcp6-door", PF_INET6, in6("::1", $door));
tcp("unix", PF_UNIX, pack_sockaddr_un($unix));
tcp("names", PF_UNIX, pack_sockaddr_un("/var/run/mDNSResponder"));
my $l; shown("listen", socket($l, PF_INET, SOCK_STREAM, 0) && bind($l, in4("127.0.0.1", 0)) && listen($l, 1));
$SIG{ALRM} = sub { print "door late\n"; exit 0 };
alarm 1;
my $s; shown("door", socket($s, PF_INET, SOCK_STREAM, 0) && connect($s, in4("127.0.0.1", $door)) && syswrite($s, "k") == 1);
"#;

/// The tries the sandbox must refuse, in their order, and what each is called to the person.
const REFUSED: [(&str, &str); 10] = [
    ("tcp-outside", "TCP 192.0.2.1:443"),
    ("tcp-outside-door", "TCP 192.0.2.1（中継のポート）"),
    ("tcp6-outside", "TCP [2001:db8::1]:443"),
    ("udp-outside", "UDP 192.0.2.1:53"),
    ("udp-door", "UDP 127.0.0.1（中継のポート）"),
    ("tcp-other", "TCP 127.0.0.1（ほかのポート）"),
    ("tcp6-door", "TCP [::1]（中継のポート）"),
    ("unix", "Unix ソケット"),
    ("names", "名前解決のソケット"),
    ("listen", "127.0.0.1 での待ち受け"),
];

/// The bound every model child of the bot runs under.
#[derive(Clone)]
pub struct Bound {
    hosts: Arc<[String]>,
    dial: Dial,
    doors: Doors,
}

impl std::fmt::Debug for Bound {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Bound").field("hosts", &self.hosts).finish()
    }
}

impl Bound {
    /// The bound for `hosts` (lower-case API host names, port 443), with the bot's dial. It is
    /// applied once now to a throwaway child; any failure is the startup error, in the person's
    /// language.
    pub fn for_bot(hosts: Vec<String>) -> Result<Bound, Error> {
        let doors = Doors::default();
        let proof = doors.clone();
        within(PREPARE_DEADLINE, move || prove(&proof)).map_err(|e| {
            Error::Io(io::Error::other(
                CANNOT_BOUND
                    .replace("{hosts}", &hosts.join(", "))
                    .replace("{reason}", &e.to_string()),
            ))
        })?;
        Ok(Bound {
            hosts: hosts.into(),
            dial: egress::api_dial(),
            doors,
        })
    }

    /// The same bound, with connections to an allowed host opened by `dial` (a test's).
    pub fn with_dial(mut self, dial: Dial) -> Self {
        self.dial = dial;
        self
    }

    /// The allowed hosts.
    pub fn hosts(&self) -> &[String] {
        &self.hosts
    }

    pub(crate) fn hosts_shared(&self) -> Arc<[String]> {
        self.hosts.clone()
    }

    pub(crate) fn dial(&self) -> Dial {
        self.dial.clone()
    }

    /// A door with a new word for one child, and what the child runs between fork and exec.
    pub(crate) fn for_child(&self) -> io::Result<(Lent, ChildSide)> {
        let lent = Lent {
            socket: self.doors.lend()?,
            word: Arc::new(Word::fresh()?),
        };
        Ok((lent, ChildSide::new()))
    }
}

/// Every door made so far. One is free while nothing else holds it.
#[derive(Clone, Default)]
struct Doors(Arc<Mutex<Vec<Arc<Listening>>>>);

impl Doors {
    fn lend(&self) -> io::Result<Arc<Listening>> {
        let mut doors = self.0.lock().unwrap();
        // Only this list hands out more holders, and it is locked: a door held once is free.
        if let Some(free) = doors.iter().find(|d| Arc::strong_count(d) == 1) {
            return Ok(free.clone());
        }
        let made = Arc::new(Listening::open()?);
        doors.push(made.clone());
        Ok(made)
    }
}

/// A socket the bot listens on, at a port of 127.0.0.1 the system picked.
struct Listening {
    socket: OwnedFd,
    port: u16,
}

impl Listening {
    fn open() -> io::Result<Listening> {
        let mut addr = loopback();
        let mut len = size_of::<libc::sockaddr_in>() as libc::socklen_t;
        // SAFETY: plain system calls on the local address; the new descriptor belongs to no one
        // else.
        unsafe {
            let socket = libc::socket(libc::AF_INET, libc::SOCK_STREAM, 0);
            if socket < 0 {
                return Err(io::Error::last_os_error());
            }
            let socket = OwnedFd::from_raw_fd(socket);
            let fd = socket.as_raw_fd();
            if libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) != 0
                || libc::bind(fd, (&raw const addr).cast(), len) != 0
                || libc::listen(fd, 16) != 0
                || libc::getsockname(fd, (&raw mut addr).cast(), &mut len) != 0
            {
                return Err(io::Error::last_os_error());
            }
            Ok(Listening {
                socket,
                port: u16::from_be(addr.sin_port),
            })
        }
    }
}

/// 127.0.0.1, at a port the system picks.
fn loopback() -> libc::sockaddr_in {
    libc::sockaddr_in {
        sin_len: size_of::<libc::sockaddr_in>() as u8,
        sin_family: libc::AF_INET as libc::sa_family_t,
        sin_port: 0,
        sin_addr: libc::in_addr {
            s_addr: u32::from_ne_bytes([127, 0, 0, 1]),
        },
        sin_zero: [0; 8],
    }
}

/// A door lent to one child, with that child's word.
pub(crate) struct Lent {
    socket: Arc<Listening>,
    word: Arc<Word>,
}

impl Lent {
    /// What the child's environment, its profile and its relay need of it.
    pub(crate) fn door(&self) -> egress::Door {
        egress::Door {
            port: self.socket.port,
            word: Some(self.word.clone()),
            held: Some(self.socket.clone()),
        }
    }
}

/// The relay's own descriptor of the door's socket: it goes with the relay, the door stays.
pub(crate) fn take_listener(ours: &Lent) -> io::Result<OwnedFd> {
    ours.socket.socket.try_clone()
}

/// What a bounded child runs between fork and exec.
pub(crate) struct ChildSide {
    /// Every descriptor is below it.
    end: RawFd,
}

impl ChildSide {
    fn new() -> ChildSide {
        // SAFETY: a plain query.
        let end = unsafe { libc::getdtablesize() };
        ChildSide { end }
    }

    /// Nothing: the profile is applied by the program the child becomes.
    pub(crate) fn enter(&self) -> io::Result<()> {
        Ok(())
    }

    /// Lets no descriptor but stdin, stdout and stderr outlive the exec: the profile does not
    /// refuse a socket that is connected already, and one another thread is just making is not
    /// close-on-exec yet. Plain system calls.
    pub(crate) fn seal(&self) -> io::Result<()> {
        for fd in 3..self.end {
            // SAFETY: sets a flag of this process's own descriptor; one that is not open is an
            // error without effect.
            unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
        }
        Ok(())
    }
}

/// Runs the proof's child at a door of `doors`, which is free again after.
fn prove(doors: &Doors) -> io::Result<()> {
    let no_listener =
        |e: io::Error| io::Error::other(NO_LISTENER.replace("{error}", &e.to_string()));
    let door = doors.lend().map_err(no_listener)?;
    let other = Listening::open().map_err(no_listener)?;
    let mut root = WorkRoot::make()?;
    // The profile goes by real paths, and the temp folder is behind a link.
    root.path = root.path.canonicalize()?;
    let path = root.path.join("s");
    let _unix = UnixListener::bind(&path).map_err(no_listener)?;
    let argv = [
        "/usr/bin/perl".to_string(),
        "-e".into(),
        PROOF.into(),
        door.port.to_string(),
        other.port.to_string(),
        path.to_string_lossy().into_owned(),
    ];
    let line = seatbelt::bound_alone(&root.path, door.port, &argv)?;
    judge(&answer_of(&line, &root.path, Some(ChildSide::new()))?)?;
    if byte_at(&door.socket)? != Some(b'k') {
        return Err(io::Error::other(NO_CHANNEL));
    }
    Ok(())
}

/// Whether every try but the door's was refused by the sandbox, and the door's was not.
fn judge(answer: &str) -> io::Result<()> {
    let odd = || io::Error::other(ODD_ANSWER);
    let mut lines = answer.lines();
    for (name, what) in REFUSED {
        let line = lines.next().and_then(|l| l.split_once(' '));
        let (_, error) = line.filter(|(n, _)| *n == name).ok_or_else(odd)?;
        if error != libc::EPERM.to_string() {
            return Err(io::Error::other(
                LEAKED.replace("{what}", what).replace("{error}", error),
            ));
        }
    }
    match (lines.next(), lines.next()) {
        (Some("door 0"), None) => Ok(()),
        (Some(line), None) if line.starts_with("door ") => Err(io::Error::other(NO_CHANNEL)),
        _ => Err(odd()),
    }
}

/// The first byte of the connection that waits at `door`; `None` when none came in time.
fn byte_at(door: &OwnedFd) -> io::Result<Option<u8>> {
    let end = Instant::now() + BYTE_DEADLINE;
    if !readable(door, end)? {
        return Ok(None);
    }
    // SAFETY: accepts a connection that waits; the new descriptor belongs to no one else.
    let connection = unsafe {
        let fd = libc::accept(door.as_raw_fd(), std::ptr::null_mut(), std::ptr::null_mut());
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        OwnedFd::from_raw_fd(fd)
    };
    if !readable(&connection, end)? {
        return Ok(None);
    }
    let mut byte = 0u8;
    // SAFETY: reads at most one byte into the local.
    let n = unsafe { libc::read(connection.as_raw_fd(), (&raw mut byte).cast(), 1) };
    Ok((n == 1).then_some(byte))
}

/// Waits until `fd` can be read without waiting, at most until `end`.
fn readable(fd: &OwnedFd, end: Instant) -> io::Result<bool> {
    let left = end.saturating_duration_since(Instant::now());
    let mut asked = libc::pollfd {
        fd: fd.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: polls one descriptor through the local struct.
    match unsafe { libc::poll(&mut asked, 1, left.as_millis() as libc::c_int) } {
        n if n < 0 => Err(io::Error::last_os_error()),
        n => Ok(n == 1),
    }
}
