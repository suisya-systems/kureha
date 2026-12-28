//! The model child's network bound (kureha#155): each model child runs in a user and network
//! namespace of its own, whose only interface is its own loopback. The one socket listening
//! there is made by the child before it runs the model program and handed to the bot, which
//! relays from it only a TLS tunnel to the model provider's API host (`egress.rs`). A seccomp
//! filter refuses the child every socket family but IPv4, IPv6 and netlink, every socketpair but
//! a stream one, and io_uring: a Unix socket by path is not bound to a network namespace, and a
//! process outside the namespace (the user's service manager, an agent) could be asked through
//! one to reach any host.
//!
//! What runs in the child between fork and exec makes plain system calls on memory made before
//! the fork, and allocates nothing. At startup the whole bound is applied to a throwaway child
//! that must then fail to reach an outside address by TCP and UDP and to make a Unix socket,
//! and must reach the bot through the handed socket; a host where any of it fails does not
//! start the bot.

use super::egress::{self, Dial};
use crate::Error;

use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::sync::Arc;
use std::time::Duration;

/// The line startup prints when the bound cannot be applied, in the person's language
/// (Japanese). `{hosts}` are the allowed hosts, `{reason}` what failed.
const CANNOT_BOUND: &str = "モデルの子プロセスのネットワークを、モデルの API ホスト（{hosts}）だけに絞れませんでした：{reason}。絞らずにはモデルを起動しないため、kureha bot を起動しません。";
const NO_NAMESPACES: &str =
    "このホストでは、ユーザー名前空間とネットワーク名前空間を作れません（{error}）";
const NO_MAPS: &str = "ユーザー名前空間に自分の uid と gid を対応づけられませんでした（{error}）";
const NO_LOOPBACK: &str =
    "新しいネットワーク名前空間でループバックを有効にできませんでした（{error}）";
const NO_LISTENER: &str = "bot の中継の受け口を子プロセス側に作れませんでした（{error}）";
const NO_FILTER: &str =
    "ソケットの種類を絞るフィルター（seccomp）を入れられませんでした（{error}）";
const NO_ARCH: &str = "この CPU（{arch}）向けのソケットのフィルターがありません";
const LEAKED: &str = "絞った試しの子プロセスが、外のアドレスか Unix ソケットへつなげました";
const NO_CHANNEL: &str = "絞った試しの子プロセスから bot の中継へつながりませんでした";
const NOT_IN_TIME: &str = "ネットワークの絞りを試す子プロセスが時間内に終わりませんでした";

/// How long the startup proof's child may take, and the whole proof.
const PROOF_DEADLINE: Duration = Duration::from_secs(5);
const PREPARE_DEADLINE: Duration = Duration::from_secs(10);

/// The stages a child reports, with the error number of the step that failed.
const STAGE_NAMESPACES: u8 = 1;
const STAGE_MAPS: u8 = 2;
const STAGE_LOOPBACK: u8 = 3;
const STAGE_LISTENER: u8 = 4;
const STAGE_FILTER: u8 = 5;
const STAGE_LEAKED: u8 = 6;
const STAGE_CHANNEL: u8 = 7;

/// A never-routed address (TEST-NET-1, RFC 5737) the proof must not reach.
const OUTSIDE: [u8; 4] = [192, 0, 2, 1];

/// The bound every model child of the bot runs under.
#[derive(Clone)]
pub struct Bound {
    hosts: Arc<[String]>,
    dial: Dial,
    prepared: Arc<Prepared>,
}

impl std::fmt::Debug for Bound {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Bound").field("hosts", &self.hosts).finish()
    }
}

/// What the child needs, made before the fork.
struct Prepared {
    uid_map: Vec<u8>,
    gid_map: Vec<u8>,
    filter: Vec<SockFilter>,
}

impl Bound {
    /// The bound for `hosts` (lower-case API host names, port 443), with the bot's dial. It is
    /// applied once now to a throwaway child, which must fail to reach an outside address and to
    /// make a Unix socket, and must reach the bot through the socket it hands over; any failure
    /// is the startup error, in the person's language.
    pub fn for_bot(hosts: Vec<String>) -> Result<Bound, Error> {
        let shown = hosts.join(", ");
        let fail = |reason: String| {
            Error::Io(io::Error::other(
                CANNOT_BOUND
                    .replace("{hosts}", &shown)
                    .replace("{reason}", &reason),
            ))
        };
        let prepared = Arc::new(Prepared::new().map_err(fail)?);
        let proof = prepared.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("kureha-netns".into())
            .spawn(move || {
                let _ = tx.send(prove(&proof));
            })
            .map_err(|e| fail(e.to_string()))?;
        rx.recv_timeout(PREPARE_DEADLINE)
            .unwrap_or_else(|_| Err(NOT_IN_TIME.to_string()))
            .map_err(fail)?;
        Ok(Bound {
            hosts: hosts.into(),
            dial: egress::api_dial(),
            prepared,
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

    /// A pair for one child: the bot's end, and what the child runs between fork and exec.
    pub(crate) fn for_child(&self) -> io::Result<(OwnedFd, ChildSide)> {
        let (ours, theirs) = pair()?;
        Ok((
            ours,
            ChildSide {
                prepared: self.prepared.clone(),
                end: theirs,
            },
        ))
    }
}

/// What a model child runs between fork and exec; the bot keeps it until the spawn returned.
pub(crate) struct ChildSide {
    prepared: Arc<Prepared>,
    end: OwnedFd,
}

impl ChildSide {
    /// The namespaces, the id maps, the loopback and the handed listener. Plain system calls.
    pub(crate) fn enter(&self) -> io::Result<()> {
        enter(&self.prepared, self.end.as_raw_fd()).map_err(|(_, e)| os_error(e))
    }

    /// The seccomp filter; last, after Landlock.
    pub(crate) fn seal(&self) -> io::Result<()> {
        seal(&self.prepared).map_err(|(_, e)| os_error(e))
    }
}

fn os_error(e: i32) -> io::Error {
    io::Error::from_raw_os_error(if e == 0 { libc::EPERM } else { e })
}

/// Takes the listener a child handed over on `ours`; an error when none is there.
pub(crate) fn take_listener(ours: &OwnedFd) -> io::Result<OwnedFd> {
    match receive(ours.as_raw_fd())? {
        Message::Listener(fd) => Ok(fd),
        _ => Err(io::Error::other(
            "the model child handed over no relay socket",
        )),
    }
}

impl Prepared {
    fn new() -> Result<Prepared, String> {
        // SAFETY: plain queries of the process's own ids.
        let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
        Ok(Prepared {
            uid_map: format!("{uid} {uid} 1").into_bytes(),
            gid_map: format!("{gid} {gid} 1").into_bytes(),
            filter: filter()?,
        })
    }
}

/// A socketpair whose messages keep their bounds (a handed descriptor, then a report).
fn pair() -> io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [0; 2];
    // SAFETY: the call writes two descriptors into the local array.
    if unsafe {
        libc::socketpair(
            libc::AF_UNIX,
            libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC,
            0,
            fds.as_mut_ptr(),
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: both descriptors were just made and belong to no one else.
    Ok(unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) })
}

fn errno() -> i32 {
    // SAFETY: reads this thread's error number.
    unsafe { *libc::__errno_location() }
}

/// Steps 1 to 4 in the child: the namespaces, the id maps, the loopback up, and a listener on
/// the relay port handed to the bot over `end`. The failing stage and error number otherwise.
fn enter(p: &Prepared, end: RawFd) -> Result<(), (u8, i32)> {
    // SAFETY: plain system calls; every pointer is to memory made before the fork or on this
    // stack, and every descriptor opened here is closed here or handed over.
    unsafe {
        if libc::unshare(libc::CLONE_NEWUSER | libc::CLONE_NEWNET) != 0 {
            return Err((STAGE_NAMESPACES, errno()));
        }
        for (path, data) in [
            (c"/proc/self/setgroups", &b"deny"[..]),
            (c"/proc/self/uid_map", &p.uid_map[..]),
            (c"/proc/self/gid_map", &p.gid_map[..]),
        ] {
            let f = libc::open(path.as_ptr(), libc::O_WRONLY | libc::O_CLOEXEC);
            if f < 0 {
                return Err((STAGE_MAPS, errno()));
            }
            let n = libc::write(f, data.as_ptr().cast(), data.len());
            let e = errno();
            libc::close(f);
            if n != data.len() as isize {
                return Err((STAGE_MAPS, e));
            }
        }
        loopback_up().map_err(|e| (STAGE_LOOPBACK, e))?;
        let l = libc::socket(libc::AF_INET, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0);
        if l < 0 {
            return Err((STAGE_LISTENER, errno()));
        }
        let addr = inet([127, 0, 0, 1], egress::PORT);
        if libc::bind(
            l,
            (&addr as *const libc::sockaddr_in).cast(),
            size_of::<libc::sockaddr_in>() as libc::socklen_t,
        ) != 0
            || libc::listen(l, 16) != 0
        {
            let e = errno();
            libc::close(l);
            return Err((STAGE_LISTENER, e));
        }
        let sent = send_fd(end, l);
        libc::close(l);
        sent.map_err(|e| (STAGE_LISTENER, e))?;
    }
    Ok(())
}

/// Step 5 in the child: no new privileges, then the seccomp filter.
fn seal(p: &Prepared) -> Result<(), (u8, i32)> {
    let prog = SockFprog {
        len: p.filter.len() as u16,
        filter: p.filter.as_ptr(),
    };
    // SAFETY: plain system calls; the program points at memory made before the fork.
    unsafe {
        if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0 {
            return Err((STAGE_FILTER, errno()));
        }
        if libc::syscall(
            libc::SYS_seccomp,
            libc::SECCOMP_SET_MODE_FILTER,
            0,
            &prog as *const SockFprog,
        ) != 0
        {
            return Err((STAGE_FILTER, errno()));
        }
    }
    Ok(())
}

/// The kernel's `struct ifreq`, with the flags member only.
#[repr(C)]
struct IfReq {
    name: [u8; 16],
    flags: libc::c_short,
    _rest: [u8; 22],
}

/// Sets `lo` up in the child's new network namespace.
fn loopback_up() -> Result<(), i32> {
    let mut req = IfReq {
        name: [0; 16],
        flags: 0,
        _rest: [0; 22],
    };
    req.name[..2].copy_from_slice(b"lo");
    // SAFETY: the requests read and write the local struct, of the kernel's size.
    unsafe {
        let s = libc::socket(libc::AF_INET, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0);
        if s < 0 {
            return Err(errno());
        }
        let r = if libc::ioctl(s, libc::SIOCGIFFLAGS as _, &mut req as *mut IfReq) != 0 {
            Err(errno())
        } else {
            req.flags |= libc::IFF_UP as libc::c_short;
            if libc::ioctl(s, libc::SIOCSIFFLAGS as _, &req as *const IfReq) != 0 {
                Err(errno())
            } else {
                Ok(())
            }
        };
        libc::close(s);
        r
    }
}

fn inet(ip: [u8; 4], port: u16) -> libc::sockaddr_in {
    libc::sockaddr_in {
        sin_family: libc::AF_INET as libc::sa_family_t,
        sin_port: port.to_be(),
        sin_addr: libc::in_addr {
            s_addr: u32::from_ne_bytes(ip),
        },
        sin_zero: [0; 8],
    }
}

/// Room for one control message holding one descriptor, aligned for `cmsghdr`.
#[repr(C, align(8))]
struct ControlBuf([u8; 64]);

/// Sends `fd` over `end` (one byte of data with it). Plain system calls on stack memory.
fn send_fd(end: RawFd, fd: RawFd) -> Result<(), i32> {
    let mut byte = *b"L";
    let mut iov = libc::iovec {
        iov_base: byte.as_mut_ptr().cast(),
        iov_len: 1,
    };
    let mut control = ControlBuf([0; 64]);
    // SAFETY: the header points at the local buffers; the macros only compute offsets in them.
    unsafe {
        let space = libc::CMSG_SPACE(size_of::<RawFd>() as u32) as usize;
        let mut msg: libc::msghdr = std::mem::zeroed();
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = control.0.as_mut_ptr().cast();
        msg.msg_controllen = space as _;
        let cmsg = libc::CMSG_FIRSTHDR(&msg);
        (*cmsg).cmsg_level = libc::SOL_SOCKET;
        (*cmsg).cmsg_type = libc::SCM_RIGHTS;
        (*cmsg).cmsg_len = libc::CMSG_LEN(size_of::<RawFd>() as u32) as _;
        std::ptr::write_unaligned(libc::CMSG_DATA(cmsg).cast::<RawFd>(), fd);
        if libc::sendmsg(end, &msg, libc::MSG_NOSIGNAL) != 1 {
            return Err(errno());
        }
    }
    Ok(())
}

/// What one message on the pair held.
enum Message {
    Listener(OwnedFd),
    /// The proof's report: the stage that failed (0: none) and its error number.
    Report(u8, i32),
    /// Nothing waiting.
    None,
}

/// Reads one message from `ours` without waiting.
fn receive(ours: RawFd) -> io::Result<Message> {
    let mut data = [0u8; 8];
    let mut iov = libc::iovec {
        iov_base: data.as_mut_ptr().cast(),
        iov_len: data.len(),
    };
    let mut control = ControlBuf([0; 64]);
    // SAFETY: the header points at the local buffers; a descriptor received is owned here.
    unsafe {
        let mut msg: libc::msghdr = std::mem::zeroed();
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = control.0.as_mut_ptr().cast();
        msg.msg_controllen = control.0.len() as _;
        let n = libc::recvmsg(ours, &mut msg, libc::MSG_DONTWAIT | libc::MSG_CMSG_CLOEXEC);
        if n < 0 {
            let e = io::Error::last_os_error();
            return match e.kind() {
                io::ErrorKind::WouldBlock => Ok(Message::None),
                _ => Err(e),
            };
        }
        let cmsg = libc::CMSG_FIRSTHDR(&msg);
        if !cmsg.is_null()
            && (*cmsg).cmsg_level == libc::SOL_SOCKET
            && (*cmsg).cmsg_type == libc::SCM_RIGHTS
        {
            let fd = std::ptr::read_unaligned(libc::CMSG_DATA(cmsg).cast::<RawFd>());
            return Ok(Message::Listener(OwnedFd::from_raw_fd(fd)));
        }
        if n == 5 {
            let e = i32::from_le_bytes([data[1], data[2], data[3], data[4]]);
            return Ok(Message::Report(data[0], e));
        }
        Ok(Message::None)
    }
}

/// The checks of the startup proof, in the bounded child: no outside address by TCP or UDP, no
/// Unix socket, and the relay socket reachable.
fn check_bound() -> Result<(), (u8, i32)> {
    let outside = inet(OUTSIDE, 443);
    let relay = inet([127, 0, 0, 1], egress::PORT);
    let len = size_of::<libc::sockaddr_in>() as libc::socklen_t;
    // SAFETY: plain system calls on stack memory; every socket made is closed.
    unsafe {
        // Each must fail with the error it names; anything else (a success too) is a leak.
        let expect = |r: libc::c_int, want: i32| {
            if r < 0 && errno() == want {
                Ok(())
            } else {
                Err((STAGE_LEAKED, if r < 0 { errno() } else { 0 }))
            }
        };
        let tcp = libc::socket(libc::AF_INET, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0);
        if tcp < 0 {
            return Err((STAGE_LEAKED, errno()));
        }
        let r = libc::connect(tcp, (&outside as *const libc::sockaddr_in).cast(), len);
        let tcp_result = expect(r, libc::ENETUNREACH);
        libc::close(tcp);
        tcp_result?;
        let udp = libc::socket(libc::AF_INET, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0);
        if udp < 0 {
            return Err((STAGE_LEAKED, errno()));
        }
        let r = libc::sendto(
            udp,
            b"x".as_ptr().cast(),
            1,
            0,
            (&outside as *const libc::sockaddr_in).cast(),
            len,
        );
        let udp_result = expect(r as libc::c_int, libc::ENETUNREACH);
        libc::close(udp);
        udp_result?;
        let unix = libc::socket(libc::AF_UNIX, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0);
        if unix >= 0 {
            libc::close(unix);
        }
        expect(unix, libc::EACCES)?;
        let mut fds = [0; 2];
        let r = libc::socketpair(
            libc::AF_UNIX,
            libc::SOCK_DGRAM | libc::SOCK_CLOEXEC,
            0,
            fds.as_mut_ptr(),
        );
        if r == 0 {
            libc::close(fds[0]);
            libc::close(fds[1]);
        }
        expect(r, libc::EACCES)?;
        let s = libc::socket(libc::AF_INET, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0);
        if s < 0 {
            return Err((STAGE_CHANNEL, errno()));
        }
        let r = libc::connect(s, (&relay as *const libc::sockaddr_in).cast(), len);
        let ok = r == 0 && libc::write(s, b"k".as_ptr().cast(), 1) == 1;
        let e = errno();
        libc::close(s);
        if !ok {
            return Err((STAGE_CHANNEL, e));
        }
    }
    Ok(())
}

/// Applies the bound in a forked child that runs the checks and reports; then the bot must find
/// the child's byte on the handed listener. The reason, in the person's language, on failure.
fn prove(p: &Prepared) -> Result<(), String> {
    let (ours, theirs) = pair().map_err(|e| NO_LISTENER.replace("{error}", &e.to_string()))?;
    let end = theirs.as_raw_fd();
    // SAFETY: the child makes only system calls on memory made before the fork, and ends with
    // `_exit`; it allocates nothing and takes no lock.
    let pid = unsafe { libc::fork() };
    if pid < 0 {
        return Err(NO_NAMESPACES.replace("{error}", &io::Error::last_os_error().to_string()));
    }
    if pid == 0 {
        crate::service::close_hold_in_child();
        let (stage, e) = match enter(p, end)
            .and_then(|()| seal(p))
            .and_then(|()| check_bound())
        {
            Ok(()) => (0u8, 0i32),
            Err(failed) => failed,
        };
        let mut report = [0u8; 5];
        report[0] = stage;
        report[1..].copy_from_slice(&e.to_le_bytes());
        // SAFETY: sends the local report and ends the child without the parent's exit handlers.
        unsafe {
            libc::send(end, report.as_ptr().cast(), 5, libc::MSG_NOSIGNAL);
            libc::_exit(0);
        }
    }
    drop(theirs);
    let Some(_) = super::isolate::wait_within(pid, PROOF_DEADLINE)
        .map_err(|e| NOT_IN_TIME.to_string() + &format!(" ({e})"))?
    else {
        return Err(NOT_IN_TIME.to_string());
    };
    let mut listener = None;
    let mut report = None;
    loop {
        match receive(ours.as_raw_fd()) {
            Ok(Message::Listener(fd)) => listener = Some(fd),
            Ok(Message::Report(stage, e)) => report = Some((stage, e)),
            Ok(Message::None) | Err(_) => break,
        }
    }
    let reason = |text: &str, e: i32| text.replace("{error}", &os_error(e).to_string());
    match report {
        None => return Err(NO_LISTENER.replace("{error}", "no report")),
        Some((0, _)) => {}
        Some((STAGE_NAMESPACES, e)) => return Err(reason(NO_NAMESPACES, e)),
        Some((STAGE_MAPS, e)) => return Err(reason(NO_MAPS, e)),
        Some((STAGE_LOOPBACK, e)) => return Err(reason(NO_LOOPBACK, e)),
        Some((STAGE_LISTENER, e)) => return Err(reason(NO_LISTENER, e)),
        Some((STAGE_FILTER, e)) => return Err(reason(NO_FILTER, e)),
        Some((STAGE_LEAKED, _)) => return Err(LEAKED.to_string()),
        Some(_) => return Err(NO_CHANNEL.to_string()),
    }
    let Some(listener) = listener else {
        return Err(NO_CHANNEL.to_string());
    };
    // The child connected and wrote before it ended: the connection waits in the backlog.
    // SAFETY: accepts on the handed listener without waiting, and reads one byte into a local.
    unsafe {
        let c = libc::accept4(
            listener.as_raw_fd(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK,
        );
        if c < 0 {
            return Err(NO_CHANNEL.to_string());
        }
        let mut b = [0u8; 1];
        let n = libc::read(c, b.as_mut_ptr().cast(), 1);
        libc::close(c);
        if n != 1 || b[0] != b'k' {
            return Err(NO_CHANNEL.to_string());
        }
    }
    Ok(())
}

/// One instruction of a classic BPF program (`struct sock_filter`).
#[repr(C)]
#[derive(Clone, Copy)]
struct SockFilter {
    code: u16,
    jt: u8,
    jf: u8,
    k: u32,
}

/// `struct sock_fprog`.
#[repr(C)]
struct SockFprog {
    len: u16,
    filter: *const SockFilter,
}

const LD_W_ABS: u16 = 0x20;
const JEQ_K: u16 = 0x15;
const JGE_K: u16 = 0x35;
const AND_K: u16 = 0x54;
const RET_K: u16 = 0x06;
const RET_ALLOW: u32 = 0x7fff_0000;
const OFFSET_NR: u32 = 0;
const OFFSET_ARCH: u32 = 4;
const OFFSET_ARG0: u32 = 16;
const OFFSET_ARG1: u32 = 24;

#[cfg(target_arch = "x86_64")]
const ARCH: Option<(u32, bool)> = Some((0xC000_003E, true));
#[cfg(target_arch = "aarch64")]
const ARCH: Option<(u32, bool)> = Some((0xC000_00B7, false));
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
const ARCH: Option<(u32, bool)> = None;

/// A program step with jumps to labels, resolved by [`assemble`].
enum Step {
    Load(u32),
    And(u32),
    /// Jump to the first label when equal to the value, else to the second (`None`: next).
    Eq(u32, usize, Option<usize>),
    Ge(u32, usize, Option<usize>),
    Ret(u32),
    Label(usize),
}

fn assemble(steps: &[Step]) -> Result<Vec<SockFilter>, String> {
    let mut at = std::collections::HashMap::new();
    let mut n = 0usize;
    for s in steps {
        match s {
            Step::Label(l) => {
                at.insert(*l, n);
            }
            _ => n += 1,
        }
    }
    let jump = |from: usize, to: Option<usize>| -> Result<u8, String> {
        let Some(l) = to else { return Ok(0) };
        let target = *at.get(&l).ok_or("label")?;
        u8::try_from(target - from - 1).map_err(|_| "jump".to_string())
    };
    let mut out = Vec::new();
    for s in steps {
        let i = out.len();
        let ins = |code, jt, jf, k| SockFilter { code, jt, jf, k };
        match s {
            Step::Label(_) => continue,
            Step::Load(k) => out.push(ins(LD_W_ABS, 0, 0, *k)),
            Step::And(k) => out.push(ins(AND_K, 0, 0, *k)),
            Step::Eq(k, t, f) => out.push(ins(JEQ_K, jump(i, Some(*t))?, jump(i, *f)?, *k)),
            Step::Ge(k, t, f) => out.push(ins(JGE_K, jump(i, Some(*t))?, jump(i, *f)?, *k)),
            Step::Ret(k) => out.push(ins(RET_K, 0, 0, *k)),
        }
    }
    Ok(out)
}

/// The seccomp program: a foreign ABI gets ENOSYS; `socket()` only for IPv4, IPv6 and netlink,
/// `socketpair()` only of stream sockets (else EACCES); `io_uring_setup` gets ENOSYS.
fn filter() -> Result<Vec<SockFilter>, String> {
    let Some((arch, x32)) = ARCH else {
        return Err(NO_ARCH.replace("{arch}", std::env::consts::ARCH));
    };
    const ALLOW: usize = 0;
    const NOSYS: usize = 1;
    const ACCES: usize = 2;
    const SOCKET: usize = 3;
    const PAIR: usize = 4;
    let errno = |e: i32| libc::SECCOMP_RET_ERRNO | (e as u32 & 0xffff);
    let mut steps = vec![
        Step::Load(OFFSET_ARCH),
        Step::Eq(arch, 10, Some(NOSYS)),
        Step::Label(10),
        Step::Load(OFFSET_NR),
    ];
    if x32 {
        // x32 system calls carry this bit; they are a foreign ABI here.
        steps.push(Step::Ge(0x4000_0000, NOSYS, None));
    }
    steps.extend([
        Step::Eq(libc::SYS_socket as u32, SOCKET, None),
        Step::Eq(libc::SYS_socketpair as u32, PAIR, None),
        Step::Eq(libc::SYS_io_uring_setup as u32, NOSYS, None),
        Step::Ret(RET_ALLOW),
        Step::Label(SOCKET),
        Step::Load(OFFSET_ARG0),
        Step::Eq(libc::AF_INET as u32, ALLOW, None),
        Step::Eq(libc::AF_INET6 as u32, ALLOW, None),
        Step::Eq(libc::AF_NETLINK as u32, ALLOW, Some(ACCES)),
        Step::Label(PAIR),
        Step::Load(OFFSET_ARG1),
        Step::And(!((libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC) as u32)),
        Step::Eq(libc::SOCK_STREAM as u32, ALLOW, Some(ACCES)),
        Step::Label(ALLOW),
        Step::Ret(RET_ALLOW),
        Step::Label(NOSYS),
        Step::Ret(errno(libc::ENOSYS)),
        Step::Label(ACCES),
        Step::Ret(errno(libc::EACCES)),
    ]);
    assemble(&steps)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_filter_assembles_with_forward_jumps_only() {
        let prog = filter().unwrap();
        assert!(prog.len() > 10);
        assert_eq!(prog.last().unwrap().code, RET_K);
    }

    /// The filter alone, in a forked child (no namespace needed): Unix sockets, datagram and
    /// seqpacket pairs and io_uring are refused; IPv4, IPv6 and stream pairs are not.
    #[test]
    fn the_filter_refuses_unix_sockets_and_keeps_inet_and_stream_pairs() {
        let p = Prepared::new().unwrap();
        // SAFETY: the child makes only system calls and ends with `_exit`.
        let pid = unsafe { libc::fork() };
        assert!(pid >= 0);
        if pid == 0 {
            let code = (|| unsafe {
                if seal(&p).is_err() {
                    return 10;
                }
                let refused = |r: libc::c_long, want: i32| r < 0 && errno() == want;
                if !refused(
                    libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0) as libc::c_long,
                    libc::EACCES,
                ) {
                    return 11;
                }
                let mut fds = [0; 2];
                for kind in [libc::SOCK_DGRAM, libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC] {
                    if !refused(
                        libc::socketpair(libc::AF_UNIX, kind, 0, fds.as_mut_ptr()) as libc::c_long,
                        libc::EACCES,
                    ) {
                        return 12;
                    }
                }
                if libc::socketpair(
                    libc::AF_UNIX,
                    libc::SOCK_STREAM | libc::SOCK_CLOEXEC,
                    0,
                    fds.as_mut_ptr(),
                ) != 0
                {
                    return 13;
                }
                if libc::socket(libc::AF_INET, libc::SOCK_STREAM, 0) < 0 {
                    return 14;
                }
                if !refused(
                    libc::syscall(libc::SYS_io_uring_setup, 1, std::ptr::null_mut::<u8>()),
                    libc::ENOSYS,
                ) {
                    return 15;
                }
                0
            })();
            // SAFETY: ends the child without the parent's exit handlers.
            unsafe { libc::_exit(code) };
        }
        let status = crate::bot::isolate::wait_within(pid, Duration::from_secs(5))
            .unwrap()
            .unwrap();
        assert!(libc::WIFEXITED(status));
        assert_eq!(libc::WEXITSTATUS(status), 0);
    }
}
