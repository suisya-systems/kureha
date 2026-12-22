//! kureha#155: the model child reaches the network only through the bot's relay, and the relay
//! passes only a TLS tunnel to an allowed API host. No outside host is used: the API host is a
//! made-up name (`api.test`) that the test's own dial maps to a stand-in server on the test's
//! loopback, and the outside address is a never-routed one (192.0.2.1, 2001:db8::1).
//!
//! The tests that run the bound for real need unprivileged user namespaces. Where the host
//! refuses to make one they report themselves as not run (`common::namespace_gate`); in CI
//! (`CI` set) that refusal is a failure, so a pass in CI shows the bound ran.

mod common;

use kureha::bot::egress::{self, Dial, OnRefused};
use kureha::bot::netns::Bound;
use kureha::bot::{
    Bot, ChildModel, Children, Config, Discord, InteractionRef, Log, Model, ModelError, Outgoing,
};
use std::io::ErrorKind;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;

const API: &str = "api.test";
/// The hang watchdog of every wait below; each wait ends on its own mark.
const WATCHDOG: Duration = Duration::from_secs(20);

/// A TLS record holding a minimal ClientHello: the server name `sni` (none when `None`), and
/// the Encrypted Client Hello extension when `ech`. Made-up bytes; no real handshake follows.
fn client_hello(sni: Option<&str>, ech: bool) -> Vec<u8> {
    let mut ext = Vec::new();
    if let Some(name) = sni {
        let name = name.as_bytes();
        let mut entry = vec![0u8];
        entry.extend((name.len() as u16).to_be_bytes());
        entry.extend(name);
        let mut data = (entry.len() as u16).to_be_bytes().to_vec();
        data.extend(entry);
        ext.extend(0u16.to_be_bytes());
        ext.extend((data.len() as u16).to_be_bytes());
        ext.extend(data);
    }
    if ech {
        ext.extend(0xfe0du16.to_be_bytes());
        ext.extend(4u16.to_be_bytes());
        ext.extend([0, 0, 0, 0]);
    }
    let mut hello = vec![0x03, 0x03];
    hello.extend([7u8; 32]);
    hello.push(0); // no session id
    hello.extend(2u16.to_be_bytes());
    hello.extend([0x13, 0x01]); // one cipher suite
    hello.extend([1, 0]); // null compression
    hello.extend((ext.len() as u16).to_be_bytes());
    hello.extend(ext);
    let mut handshake = vec![1u8];
    handshake.extend(&(hello.len() as u32).to_be_bytes()[1..]);
    handshake.extend(hello);
    let mut record = vec![0x16, 0x03, 0x01];
    record.extend((handshake.len() as u16).to_be_bytes());
    record.extend(handshake);
    record
}

/// What the stand-in API server saw.
#[derive(Debug, PartialEq, Eq)]
enum Seen {
    Accepted,
    /// The first record of a tunnel, as it arrived.
    Got(Vec<u8>),
    /// The tunnel was closed from the relay's side.
    Eof,
}

/// A stand-in API server on the test's loopback: it reads one TLS record, answers `pong`, and
/// reports when the tunnel closes. Its address, and what it saw.
async fn stand_in_api() -> (std::net::SocketAddr, mpsc::UnboundedReceiver<Seen>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = listener.accept().await {
            let tx = tx.clone();
            let _ = tx.send(Seen::Accepted);
            tokio::spawn(async move {
                let mut head = [0u8; 5];
                if s.read_exact(&mut head).await.is_err() {
                    let _ = tx.send(Seen::Eof);
                    return;
                }
                let len = usize::from(u16::from_be_bytes([head[3], head[4]]));
                let mut body = vec![0u8; len];
                if s.read_exact(&mut body).await.is_err() {
                    let _ = tx.send(Seen::Eof);
                    return;
                }
                let mut got = head.to_vec();
                got.extend(body);
                let _ = tx.send(Seen::Got(got));
                let _ = s.write_all(b"pong").await;
                let mut rest = [0u8; 64];
                loop {
                    match s.read(&mut rest).await {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {}
                    }
                }
                let _ = tx.send(Seen::Eof);
            });
        }
    });
    (addr, rx)
}

/// The test's dial: `api.test` is the stand-in server; any other host is a test failure.
fn test_dial(addr: std::net::SocketAddr) -> Dial {
    Arc::new(move |host: String| {
        Box::pin(async move {
            assert_eq!(host, API, "the relay dialed a host it was not allowed");
            TcpStream::connect(addr).await
        })
    })
}

async fn next_seen(rx: &mut mpsc::UnboundedReceiver<Seen>) -> Seen {
    tokio::time::timeout(WATCHDOG, rx.recv())
        .await
        .expect("the stand-in API server saw nothing in time")
        .unwrap()
}

/// Sends `head` to the relay at `addr`; the status line's code, and the stream.
async fn ask_relay(addr: std::net::SocketAddr, head: &str) -> (String, TcpStream) {
    let mut s = TcpStream::connect(addr).await.unwrap();
    s.write_all(head.as_bytes()).await.unwrap();
    let mut got = Vec::new();
    let mut b = [0u8; 1];
    while !got.ends_with(b"\r\n\r\n") {
        match s.read(&mut b).await {
            Ok(1) => got.push(b[0]),
            _ => break,
        }
    }
    let text = String::from_utf8_lossy(&got).into_owned();
    let code = text.split(' ').nth(1).unwrap_or("closed").to_string();
    (code, s)
}

async fn reads_end(s: &mut TcpStream) -> bool {
    let mut b = [0u8; 16];
    matches!(
        tokio::time::timeout(WATCHDOG, s.read(&mut b)).await,
        Ok(Ok(0)) | Ok(Err(_))
    )
}

fn connect(target: &str) -> String {
    format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n\r\n")
}

#[tokio::test]
async fn the_relay_passes_only_a_tunnel_to_an_allowed_host() {
    let (api, mut seen) = stand_in_api().await;
    let refused: Arc<Mutex<Vec<Option<String>>>> = Arc::default();
    let noted = refused.clone();
    let on_refused: OnRefused = Arc::new(move |t| noted.lock().unwrap().push(t));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let relay = listener.local_addr().unwrap();
    let serving = tokio::spawn(egress::serve_with(
        listener,
        vec![API.to_string()],
        test_dial(api),
        on_refused,
    ));

    for head in [
        connect("other.test:443"),
        connect("api.test:80"),
        connect("127.0.0.1:443"),
        "GET http://api.test/ HTTP/1.1\r\nHost: api.test\r\n\r\n".to_string(),
    ] {
        let (code, mut s) = ask_relay(relay, &head).await;
        assert_eq!(code, "403", "{head}");
        assert!(reads_end(&mut s).await, "{head}");
    }
    for hello in [
        client_hello(Some("other.test"), false),
        client_hello(None, false),
        client_hello(Some(API), true),
    ] {
        let (code, mut s) = ask_relay(relay, &connect("api.test:443")).await;
        assert_eq!(code, "200");
        s.write_all(&hello).await.unwrap();
        assert!(
            reads_end(&mut s).await,
            "a tunnel with a wrong hello stayed open"
        );
    }
    assert!(
        seen.try_recv().is_err(),
        "the stand-in API server was dialed"
    );

    let hello = client_hello(Some(API), false);
    let (code, mut s) = ask_relay(relay, &connect("API.TEST:443")).await;
    assert_eq!(code, "200");
    s.write_all(&hello).await.unwrap();
    let mut pong = [0u8; 4];
    tokio::time::timeout(WATCHDOG, s.read_exact(&mut pong))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&pong, b"pong");
    assert_eq!(next_seen(&mut seen).await, Seen::Accepted);
    assert_eq!(next_seen(&mut seen).await, Seen::Got(hello));

    let refused = refused.lock().unwrap().clone();
    assert!(
        refused.contains(&Some("other.test".to_string())),
        "{refused:?}"
    );
    assert!(refused.contains(&None), "{refused:?}");
    serving.abort();
}

struct StandIn(mpsc::UnboundedSender<(u64, Outgoing)>);

impl Discord for StandIn {
    async fn send(&self, channel: u64, msg: Outgoing) -> Result<(), String> {
        let _ = self.0.send((channel, msg));
        Ok(())
    }
    async fn open_dm(&self, user: u64) -> Result<u64, String> {
        Ok(1000 + user)
    }
    async fn respond(&self, _: &InteractionRef, _: Outgoing) -> Result<(), String> {
        Ok(())
    }
    async fn defer(&self, _: &InteractionRef) -> Result<(), String> {
        Ok(())
    }
    async fn followup(&self, _: &InteractionRef, _: Outgoing) -> Result<(), String> {
        Ok(())
    }
}

struct Quiet;
impl Log for Quiet {
    fn line(&self, _: &str) {}
}

struct Silent;
impl Model for Silent {
    async fn ask(&self, _: &Arc<Children>, _: String) -> Result<String, ModelError> {
        Ok("ok".to_string())
    }
}

#[tokio::test]
async fn a_refused_host_is_told_to_the_person_once_by_dm() {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let bot = Bot::new(
        Config {
            person: 7,
            defer_after: Duration::from_secs(3),
            stop_limit: Duration::from_secs(5),
        },
        Arc::new(StandIn(tx)),
        Silent,
        Arc::new(Quiet),
    );
    let looper = bot.clone();
    tokio::spawn(async move { looper.egress_loop(vec!["api.anthropic.com".into()]).await });
    let children = bot.children().clone();
    children.note_refused(Some("login.test".into()));
    children.note_refused(Some("login.test".into()));
    children.note_refused(None);
    children.note_refused(Some("login.test".into()));

    let mut texts = Vec::new();
    for _ in 0..2 {
        let (channel, msg) = tokio::time::timeout(WATCHDOG, rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(channel, 1007);
        assert!(msg.buttons.is_empty());
        texts.push(msg.text);
    }
    assert_eq!(
        texts,
        [
            "モデルの子プロセスが login.test へつなごうとしましたが、ネットワークの絞りで断りました。モデルのサインインの更新などに要るホストなら、KUREHA_MODEL_API_HOSTS に足してください（いまは api.anthropic.com）。",
            "モデルの子プロセスが 名前として読めない宛先 へつなごうとしましたが、ネットワークの絞りで断りました。モデルのサインインの更新などに要るホストなら、KUREHA_MODEL_API_HOSTS に足してください（いまは api.anthropic.com）。",
        ]
    );
    // Told once per target: a third refusal of the same targets brings nothing.
    children.note_refused(None);
    assert!(
        tokio::time::timeout(Duration::from_millis(500), rx.recv())
            .await
            .is_err(),
        "a target was told twice"
    );
}

#[test]
fn a_bad_api_host_setting_is_refused_in_japanese() {
    for bad in ["api.test:443", "1.2.3.4", "a b", "", "api.test,", "-x.test"] {
        let err = kureha::bot::config::parse_api_hosts(bad)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("KUREHA_MODEL_API_HOSTS の「")
                && err.contains("」はホスト名として読めません"),
            "{bad}: {err}"
        );
    }
    assert_eq!(
        kureha::bot::config::parse_api_hosts(" API.anthropic.com , login.test ").unwrap(),
        ["api.anthropic.com", "login.test"]
    );
}

/// Puts this thread (and the threads and children it starts) under a seccomp filter that
/// refuses `unshare` with EPERM, as a host without user namespaces does.
#[cfg(target_os = "linux")]
fn refuse_unshare_on_this_thread() {
    #[repr(C)]
    struct Filter {
        code: u16,
        jt: u8,
        jf: u8,
        k: u32,
    }
    #[repr(C)]
    struct Prog {
        len: u16,
        filter: *const Filter,
    }
    let prog = [
        Filter {
            code: 0x20,
            jt: 0,
            jf: 0,
            k: 0,
        },
        Filter {
            code: 0x15,
            jt: 0,
            jf: 1,
            k: libc::SYS_unshare as u32,
        },
        Filter {
            code: 0x06,
            jt: 0,
            jf: 0,
            k: libc::SECCOMP_RET_ERRNO | libc::EPERM as u32,
        },
        Filter {
            code: 0x06,
            jt: 0,
            jf: 0,
            k: 0x7fff_0000,
        },
    ];
    let p = Prog {
        len: prog.len() as u16,
        filter: prog.as_ptr(),
    };
    // SAFETY: plain system calls on this test's own thread, with a program on its stack.
    unsafe {
        assert_eq!(libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0), 0);
        assert_eq!(
            libc::syscall(
                libc::SYS_seccomp,
                libc::SECCOMP_SET_MODE_FILTER,
                0,
                &p as *const Prog
            ),
            0,
            "seccomp: {}",
            std::io::Error::last_os_error()
        );
    }
}

#[cfg(target_os = "linux")]
#[test]
fn a_host_that_cannot_hold_the_bound_says_so_in_japanese() {
    refuse_unshare_on_this_thread();
    let err = Bound::for_bot(vec![API.to_string()])
        .unwrap_err()
        .to_string();
    assert!(
        err.starts_with(
            "モデルの子プロセスのネットワークを、モデルの API ホスト（api.test）だけに絞れませんでした："
        ),
        "{err}"
    );
    assert!(
        err.contains("このホストでは、ユーザー名前空間とネットワーク名前空間を作れません"),
        "{err}"
    );
    assert!(
        err.ends_with("絞らずにはモデルを起動しないため、kureha bot を起動しません。"),
        "{err}"
    );
}

#[test]
fn doctor_names_a_bad_api_host_setting() {
    let dir = scratch("doctor-bad");
    // A test fixture: it runs the built kureha binary, not product code (kureha#63).
    #[allow(clippy::disallowed_methods)]
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_kureha"))
        .arg("doctor")
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", &dir)
        .env("KUREHA_DB", dir.join("kureha.db"))
        .env("KUREHA_MODEL", r#"["sh"]"#)
        .env("KUREHA_MODEL_API_HOSTS", "api.test:443")
        .output()
        .unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    let line = text
        .lines()
        .find(|l| l.contains("KUREHA_MODEL:"))
        .unwrap_or_default();
    assert!(line.starts_with("FAIL KUREHA_MODEL:"), "{text}");
    assert!(
        line.contains("KUREHA_MODEL_API_HOSTS の「api.test:443」はホスト名として読めません"),
        "{text}"
    );
}

fn scratch(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("kureha-egress-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// The bound for real, with the test's dial for `api.test`. Fails where the host has no
/// unprivileged user namespaces.
fn bound(api: std::net::SocketAddr) -> Bound {
    Bound::for_bot(vec![API.to_string()])
        .unwrap_or_else(|e| panic!("the bound could not be applied here: {e}"))
        .with_dial(test_dial(api))
}

/// The bounded child's tries, one line each (see the test). `argv`: the test's host-side TCP
/// port, UDP port, Unix stream path, Unix datagram path, and the ClientHello in hex.
const TRIES: &str = r#"
import errno, os, socket, sys
def name(e):
    return errno.errorcode.get(e.errno, str(e.errno))
def tcp(family, addr):
    try:
        s = socket.socket(family, socket.SOCK_STREAM)
    except OSError as e:
        return name(e)
    try:
        s.connect(addr)
        return "opened"
    except OSError as e:
        return name(e)
    finally:
        s.close()
out = []
out.append("tcp-host " + tcp(socket.AF_INET, ("127.0.0.1", int(sys.argv[1]))))
out.append("tcp-out " + tcp(socket.AF_INET, ("192.0.2.1", 443)))
out.append("tcp6-out " + tcp(socket.AF_INET6, ("2001:db8::1", 443)))
u = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
for label, addr in (("udp-out", ("192.0.2.1", 53)), ("udp-host", ("127.0.0.1", int(sys.argv[2])))):
    try:
        u.sendto(b"x", addr)
        out.append(label + " sent")
    except OSError as e:
        out.append(label + " " + name(e))
try:
    socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    out.append("unix opened")
except OSError as e:
    out.append("unix " + name(e))
for kind, label in ((socket.SOCK_DGRAM, "pair-dgram"), (socket.SOCK_SEQPACKET, "pair-seqpacket")):
    try:
        socket.socketpair(socket.AF_UNIX, kind)
        out.append(label + " opened")
    except OSError as e:
        out.append(label + " " + name(e))
a, b = socket.socketpair(socket.AF_UNIX, socket.SOCK_STREAM)
try:
    a.connect(sys.argv[3])
    out.append("pair-connect opened")
except OSError as e:
    out.append("pair-connect " + name(e))
try:
    a.sendto(b"x", sys.argv[4])
    out.append("pair-sendto sent")
except OSError as e:
    out.append("pair-sendto " + name(e))
host, port = os.environ["HTTPS_PROXY"].rsplit("/", 1)[1].split(":")
def through(target):
    s = socket.create_connection((host, int(port)))
    s.sendall(("CONNECT %s HTTP/1.1\r\nHost: %s\r\n\r\n" % (target, target)).encode())
    head = b""
    while b"\r\n\r\n" not in head:
        c = s.recv(1)
        if not c:
            break
        head += c
    return s, (head.split(b" ")[1].decode() if head else "closed")
s, code = through("other.test:443")
out.append("proxy-other " + code)
s.close()
s, code = through("api.test:443")
out.append("proxy-api " + code)
s.sendall(bytes.fromhex(sys.argv[5]))
reply = b""
while len(reply) < 4:
    c = s.recv(4 - len(reply))
    if not c:
        break
    reply += c
out.append("tunnel " + reply.decode())
s.close()
out.append("prompt " + sys.stdin.read())
print("\n".join(out))
"#;

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_model_child_reaches_only_the_relay() {
    if !common::namespace_gate("the_model_child_reaches_only_the_relay") {
        return;
    }
    let (api, mut seen) = stand_in_api().await;
    let dir = scratch("child");
    // What the child must not reach, all on the test's own (host) side.
    let tcp = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    tcp.set_nonblocking(true).unwrap();
    let udp = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    udp.set_nonblocking(true).unwrap();
    let stream_path = dir.join("stream.sock");
    let unix = std::os::unix::net::UnixListener::bind(&stream_path).unwrap();
    unix.set_nonblocking(true).unwrap();
    let dgram_path = dir.join("dgram.sock");
    let dgram = std::os::unix::net::UnixDatagram::bind(&dgram_path).unwrap();
    dgram.set_nonblocking(true).unwrap();

    let hello = client_hello(Some(API), false);
    let argv = vec![
        "python3".to_string(),
        "-I".into(),
        "-c".into(),
        TRIES.into(),
        tcp.local_addr().unwrap().port().to_string(),
        udp.local_addr().unwrap().port().to_string(),
        stream_path.display().to_string(),
        dgram_path.display().to_string(),
        hex(&hello),
    ];
    let model = ChildModel::new(argv).with_bound(bound(api));
    let children = Arc::new(Children::new());
    let answer = tokio::time::timeout(WATCHDOG, model.ask(&children, "handed prompt".to_string()))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        answer,
        "tcp-host ECONNREFUSED\ntcp-out ENETUNREACH\ntcp6-out ENETUNREACH\n\
         udp-out ENETUNREACH\nudp-host sent\nunix EACCES\npair-dgram EACCES\n\
         pair-seqpacket EACCES\npair-connect EISCONN\npair-sendto EISCONN\n\
         proxy-other 403\nproxy-api 200\ntunnel pong\nprompt handed prompt"
    );
    assert_eq!(tcp.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
    let mut b = [0u8; 16];
    assert_eq!(udp.recv(&mut b).unwrap_err().kind(), ErrorKind::WouldBlock);
    assert_eq!(unix.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
    assert_eq!(
        dgram.recv(&mut b).unwrap_err().kind(),
        ErrorKind::WouldBlock
    );

    assert_eq!(next_seen(&mut seen).await, Seen::Accepted);
    assert_eq!(next_seen(&mut seen).await, Seen::Got(hello));
    assert_eq!(next_seen(&mut seen).await, Seen::Eof);
    tokio::time::timeout(WATCHDOG, children.wait_relays(0))
        .await
        .expect("the relay outlived its child");
    assert!(seen.try_recv().is_err(), "the stand-in API server saw more");
    assert!(
        children.refused().contains(&Some("other.test".to_string())),
        "{:?}",
        children.refused()
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A child that opens a tunnel to `api.test` (the stand-in server sees it) and then sleeps.
const OPEN_AND_WAIT: &str = r#"
import os, socket, sys, time
host, port = os.environ["HTTPS_PROXY"].rsplit("/", 1)[1].split(":")
s = socket.create_connection((host, int(port)))
s.sendall(b"CONNECT api.test:443 HTTP/1.1\r\nHost: api.test:443\r\n\r\n")
head = b""
while b"\r\n\r\n" not in head:
    head += s.recv(1)
s.sendall(bytes.fromhex(sys.argv[1]))
s.recv(4)
time.sleep(60)
"#;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_relay_ends_with_its_child_on_deadline_and_on_stop() {
    if !common::namespace_gate("a_relay_ends_with_its_child_on_deadline_and_on_stop") {
        return;
    }
    for by_stop in [false, true] {
        let (api, mut seen) = stand_in_api().await;
        let hello = client_hello(Some(API), false);
        let argv = vec![
            "python3".to_string(),
            "-I".into(),
            "-c".into(),
            OPEN_AND_WAIT.into(),
            hex(&hello),
        ];
        let model = Arc::new(ChildModel::new(argv).with_bound(bound(api)));
        let children = Arc::new(Children::new());
        let (m, c) = (model.clone(), children.clone());
        let call = tokio::spawn(async move {
            if by_stop {
                m.ask(&c, String::new()).await
            } else {
                m.ask_within(&c, String::new(), Duration::from_secs(2))
                    .await
            }
        });
        assert_eq!(next_seen(&mut seen).await, Seen::Accepted);
        assert_eq!(next_seen(&mut seen).await, Seen::Got(hello));
        assert_eq!(children.relays(), 1);
        if by_stop {
            children.stop_all(Duration::from_secs(5)).await;
        }
        let result = tokio::time::timeout(WATCHDOG, call).await.unwrap().unwrap();
        if by_stop {
            assert_eq!(result, Err(ModelError::Stopped));
        } else {
            assert_eq!(result, Err(ModelError::TimedOut));
        }
        tokio::time::timeout(WATCHDOG, children.wait_relays(0))
            .await
            .expect("the relay outlived its child");
        assert_eq!(
            next_seen(&mut seen).await,
            Seen::Eof,
            "the open tunnel was not closed (stop: {by_stop})"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_call_names_the_host_its_relay_refused() {
    if !common::namespace_gate("a_failed_call_names_the_host_its_relay_refused") {
        return;
    }
    let (api, _seen) = stand_in_api().await;
    let script = r#"
import os, socket, sys
host, port = os.environ["HTTPS_PROXY"].rsplit("/", 1)[1].split(":")
s = socket.create_connection((host, int(port)))
s.sendall(b"CONNECT login.test:443 HTTP/1.1\r\nHost: login.test:443\r\n\r\n")
s.recv(64)
sys.exit(1)
"#;
    let argv = vec![
        "python3".to_string(),
        "-I".into(),
        "-c".into(),
        script.into(),
    ];
    let model = ChildModel::new(argv).with_bound(bound(api));
    let children = Arc::new(Children::new());
    let err = tokio::time::timeout(WATCHDOG, model.ask(&children, String::new()))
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
    assert_eq!(children.refused(), [Some("login.test".to_string())]);
}

#[test]
fn doctor_names_the_hosts_of_the_bound() {
    if !common::namespace_gate("doctor_names_the_hosts_of_the_bound") {
        return;
    }
    use std::os::unix::fs::PermissionsExt;
    let dir = scratch("doctor-ok");
    // A `claude` stand-in, only found and checked for being executable; never run. Its tools
    // are off in `KUREHA_MODEL`, so the line is `ok` (kureha#156).
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let claude = bin.join("claude");
    std::fs::write(&claude, "#!/bin/sh\nexit 1\n").unwrap();
    std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755)).unwrap();
    // A test fixture: it runs the built kureha binary, not product code (kureha#63).
    #[allow(clippy::disallowed_methods)]
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_kureha"))
        .arg("doctor")
        .env_clear()
        .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
        .env("HOME", &dir)
        .env("KUREHA_DB", dir.join("kureha.db"))
        .env(
            "KUREHA_MODEL",
            r#"["claude","-p","--tools","","--strict-mcp-config"]"#,
        )
        .env("KUREHA_MODEL_API_HOSTS", "api.test, login.test")
        .output()
        .unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(
        text.lines().any(|l| l.starts_with("ok   KUREHA_MODEL:")
            && l.contains("its network goes only to api.test, login.test")),
        "{text}"
    );
}
