//! The relay through which a model child reaches its provider (kureha#155).
//!
//! The model child runs in a network namespace of its own (`netns.rs`); the one socket that
//! listens there was made by the child and handed to the bot. This relay accepts on it and
//! passes a connection on only when it is an HTTP `CONNECT` to one of the allowed API hosts on
//! port 443, whose first TLS record is a ClientHello naming that same host (and no Encrypted
//! Client Hello). Then, and only then, it dials that host from the bot's own network and copies
//! bytes both ways; it never decrypts. Anything else is answered 403, or closed, and nothing is
//! dialed.
//!
//! On macOS there is no such namespace: the bot itself listens, on its own loopback
//! (`netns_macos.rs`), where any program of the machine can connect. There the relay also asks
//! for a [`Word`] only this child was given, before it looks at anything else (kureha#221).

use std::any::Any;
use std::future::Future;
use std::io::{self, Read};
use std::os::fd::OwnedFd;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

/// The port the relay socket listens on inside the child's own namespace, where every port is
/// free. The child is pointed at it by `HTTPS_PROXY`.
pub const PORT: u16 = 3128;

/// How long the request head, and then the first TLS record, may take each.
const READ_DEADLINE: Duration = Duration::from_secs(10);
/// How long the dial of the API host may take.
const DIAL_DEADLINE: Duration = Duration::from_secs(10);
/// The longest request head read.
const MAX_HEAD: usize = 4096;
/// The longest TLS record (RFC 8446, 5.1).
const MAX_RECORD: usize = 16384;
/// Connections relayed at once for one child.
const MAX_AT_ONCE: usize = 16;

const FORBIDDEN: &[u8] =
    b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
const ESTABLISHED: &[u8] = b"HTTP/1.1 200 Connection Established\r\n\r\n";
const NO_WORD: &[u8] = b"HTTP/1.1 407 Proxy Authentication Required\r\nProxy-Authenticate: Basic realm=\"kureha\"\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";

/// The user name that goes with a [`Word`] in the proxy's URL.
const WORD_USER: &str = "kureha";

/// The extension types read from a ClientHello.
const EXT_SERVER_NAME: u16 = 0;
const EXT_ENCRYPTED_CLIENT_HELLO: u16 = 0xfe0d;

/// Opens the connection to an allowed host (`host`, port 443). The bot's is [`api_dial`]; a
/// test puts in its own.
pub type Dial = Arc<
    dyn Fn(String) -> Pin<Box<dyn Future<Output = io::Result<TcpStream>> + Send>> + Send + Sync,
>;

/// What a refused connection named: the host it asked for when that reads as a host name, else
/// `None`. Called once per refused connection.
pub type OnRefused = Arc<dyn Fn(Option<String>) + Send + Sync>;

/// The bot's dial: the host on port 443, from the bot's own network, within 10 s.
pub fn api_dial() -> Dial {
    Arc::new(|host: String| {
        Box::pin(async move {
            tokio::time::timeout(DIAL_DEADLINE, TcpStream::connect((host.as_str(), 443)))
                .await
                .unwrap_or_else(|_| Err(io::Error::other(format!("{host}: no answer in time"))))
        })
    })
}

/// The words of the DM that tells the person the relay refused `target` (kureha#155), in their
/// language (Japanese). `hosts` are the allowed ones.
pub fn refused_words(target: Option<&str>, hosts: &[String]) -> String {
    format!(
        "モデルの子プロセスが {} へつなごうとしましたが、ネットワークの絞りで断りました。モデルのサインインの更新などに要るホストなら、KUREHA_MODEL_API_HOSTS に足してください（いまは {}）。",
        target.unwrap_or("名前として読めない宛先"),
        hosts.join(", ")
    )
}

/// What a relay asks of every connection where other programs can reach it too (kureha#221): 32
/// random bytes in hex, new for each child, which finds it in its proxy variables. It goes on no
/// command line and in no log.
pub struct Word(String);

impl std::fmt::Debug for Word {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Word(..)")
    }
}

impl Word {
    /// A new one, from the system's random bytes.
    pub fn fresh() -> io::Result<Word> {
        let mut bytes = [0u8; 32];
        std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
        Ok(Word(bytes.iter().map(|b| format!("{b:02x}")).collect()))
    }

    /// Whether `head` shows the word, in exactly one `Proxy-Authorization: Basic` header.
    fn shown_in(&self, head: &[u8]) -> bool {
        let text = String::from_utf8_lossy(head);
        let mut shown = text
            .split("\r\n")
            .skip(1)
            .filter_map(|line| line.split_once(':'))
            .filter(|(name, _)| name.trim().eq_ignore_ascii_case("proxy-authorization"))
            .map(|(_, value)| value.trim());
        let (Some(value), None) = (shown.next(), shown.next()) else {
            return false;
        };
        let Some((scheme, given)) = value.split_once(' ') else {
            return false;
        };
        let expected = base64(format!("{WORD_USER}:{}", self.0).as_bytes());
        scheme.eq_ignore_ascii_case("basic") && same(given.trim().as_bytes(), expected.as_bytes())
    }
}

/// Whether both are equal, in a time that tells nothing of where they differ.
fn same(a: &[u8], b: &[u8]) -> bool {
    let differ = a.iter().zip(b).fold(0, |d, (x, y)| d | (x ^ y));
    a.len() == b.len() && std::hint::black_box(differ) == 0
}

/// Standard base64, padded (RFC 4648, 4).
fn base64(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let at = |i: usize| u32::from(chunk.get(i).copied().unwrap_or(0));
        let bits = at(0) << 16 | at(1) << 8 | at(2);
        for i in 0..4 {
            out.push(if i <= chunk.len() {
                char::from(DIGITS[(bits >> (18 - 6 * i)) as usize & 63])
            } else {
                '='
            });
        }
    }
    out
}

/// The proxy a bounded child is pointed at: `port` of the loopback, with the relay's word when
/// it asks for one.
pub fn proxy_url(port: u16, word: Option<&Word>) -> String {
    match word {
        Some(Word(word)) => format!("http://{WORD_USER}:{word}@127.0.0.1:{port}"),
        None => format!("http://127.0.0.1:{port}"),
    }
}

/// How one child reaches its relay.
pub(crate) struct Door {
    pub(crate) port: u16,
    /// What the relay asks for; `None` where no other program can reach it.
    pub(crate) word: Option<Arc<Word>>,
    /// What stays lent to the child until its relay ends.
    pub(crate) held: Option<Arc<dyn Any + Send + Sync>>,
}

/// Serves the relay on the listener behind a child's `door`, until the task is dropped; dropping
/// it drops every connection it relays, and gives back what the door holds.
pub(crate) async fn serve_fd(
    listener: OwnedFd,
    door: Door,
    hosts: Arc<[String]>,
    dial: Dial,
    refused: OnRefused,
) -> io::Result<()> {
    let _held = door.held;
    let listener = std::net::TcpListener::from(listener);
    listener.set_nonblocking(true)?;
    let listener = TcpListener::from_std(listener)?;
    serve_asking(listener, door.word, hosts.to_vec(), dial, refused).await;
    Ok(())
}

/// Serves the relay on `listener` for the allowed `hosts` (lower-case names), opening each
/// passed connection with `dial`. Runs until dropped; dropping it drops every connection.
pub async fn serve_with(listener: TcpListener, hosts: Vec<String>, dial: Dial, refused: OnRefused) {
    serve_asking(listener, None, hosts, dial, refused).await;
}

/// [`serve_with`], but with a `word` every connection must show it first. One that does not is
/// answered 407 and closed: it is not this child's, so `refused` is not told, and only the first
/// is logged.
pub async fn serve_asking(
    listener: TcpListener,
    word: Option<Arc<Word>>,
    hosts: Vec<String>,
    dial: Dial,
    refused: OnRefused,
) {
    let hosts: Arc<[String]> = hosts.into();
    let logged = Arc::new(AtomicBool::new(false));
    let room = Arc::new(Semaphore::new(MAX_AT_ONCE));
    let mut conns = JoinSet::new();
    loop {
        while conns.try_join_next().is_some() {}
        let Ok(permit) = room.clone().acquire_owned().await else {
            return;
        };
        let Ok((stream, _)) = listener.accept().await else {
            // Out of descriptors and the like: wait a little rather than spin.
            tokio::time::sleep(Duration::from_millis(100)).await;
            continue;
        };
        let (hosts, dial, refused) = (hosts.clone(), dial.clone(), refused.clone());
        let (word, logged) = (word.clone(), logged.clone());
        conns.spawn(async move {
            let _permit = permit;
            let asked = word.as_deref().map(|word| (word, &*logged));
            relay(stream, asked, &hosts, &dial, &refused).await;
        });
    }
}

/// One connection: the word when one is `asked`, the CONNECT, the ClientHello, then the copy.
async fn relay(
    mut child: TcpStream,
    asked: Option<(&Word, &AtomicBool)>,
    hosts: &[String],
    dial: &Dial,
    refused: &OnRefused,
) {
    let refuse = |target: Option<String>| {
        let shown: String = target
            .as_deref()
            .unwrap_or("?")
            .chars()
            .take(100)
            .map(|c| if c.is_control() { '?' } else { c })
            .collect();
        eprintln!("kureha: refused a model child's connection to {shown}");
        refused(target);
    };
    let read = within(read_head(&mut child)).await;
    if let Some((word, logged)) = asked
        && !read.as_ref().is_some_and(|(head, _)| word.shown_in(head))
    {
        let _ = child.write_all(NO_WORD).await;
        if !logged.swap(true, Ordering::Relaxed) {
            eprintln!(
                "kureha: refused a connection to a model child's relay without its word (logged once per relay)"
            );
        }
        return;
    }
    let (head, rest) = match read {
        Some(read) => read,
        None => {
            let _ = child.write_all(FORBIDDEN).await;
            refuse(None);
            return;
        }
    };
    let Some(host) = connect_target(&head, hosts) else {
        let _ = child.write_all(FORBIDDEN).await;
        refuse(asked_host(&head));
        return;
    };
    if child.write_all(ESTABLISHED).await.is_err() {
        return;
    }
    let Some(hello) = within(read_record(&mut child, rest)).await else {
        refuse(Some(host));
        return;
    };
    match server_name(&hello) {
        Some(name) if name.eq_ignore_ascii_case(host.as_bytes()) => {}
        Some(name) => {
            let name = String::from_utf8_lossy(name).to_ascii_lowercase();
            refuse(Some(name).filter(|n| super::config::is_host_name(n)));
            return;
        }
        None => {
            refuse(Some(host));
            return;
        }
    }
    let Ok(mut upstream) = dial(host).await else {
        return;
    };
    if upstream.write_all(&hello).await.is_err() {
        return;
    }
    let _ = tokio::io::copy_bidirectional(&mut child, &mut upstream).await;
}

/// `read` under [`READ_DEADLINE`]; `None` when it failed or was late.
async fn within<T>(read: impl Future<Output = Option<T>>) -> Option<T> {
    tokio::time::timeout(READ_DEADLINE, read)
        .await
        .ok()
        .flatten()
}

/// The request head up to its blank line, and the bytes read after it.
async fn read_head(child: &mut TcpStream) -> Option<(Vec<u8>, Vec<u8>)> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 1024];
    loop {
        if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let rest = buf.split_off(end + 4);
            return Some((buf, rest));
        }
        if buf.len() > MAX_HEAD {
            return None;
        }
        let n = child.read(&mut chunk).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
}

/// The allowed host a head's request line asks for: exactly `CONNECT <host>:443 HTTP/1.x`.
fn connect_target(head: &[u8], hosts: &[String]) -> Option<String> {
    let line = std::str::from_utf8(head.split(|b| *b == b'\r').next()?).ok()?;
    let mut parts = line.split(' ');
    let (method, target, version) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() || method != "CONNECT" || !matches!(version, "HTTP/1.1" | "HTTP/1.0")
    {
        return None;
    }
    let (host, port) = target.rsplit_once(':')?;
    let host = host.to_ascii_lowercase();
    (port == "443" && hosts.contains(&host)).then_some(host)
}

/// The host a refused head asked for, when its request line names one that reads as a host
/// name (a CONNECT target, or the host of an absolute URL).
fn asked_host(head: &[u8]) -> Option<String> {
    let line = String::from_utf8_lossy(head.split(|b| *b == b'\r').next()?).into_owned();
    let target = line.split(' ').nth(1)?;
    let authority = match target.split_once("://") {
        Some((_, rest)) => rest.split('/').next()?,
        None => target,
    };
    let host = authority
        .rsplit_once(':')
        .map_or(authority, |(h, _)| h)
        .to_ascii_lowercase();
    super::config::is_host_name(&host).then_some(host)
}

/// The first TLS record (its 5-byte header with it), from `rest` and then the child.
async fn read_record(child: &mut TcpStream, mut buf: Vec<u8>) -> Option<Vec<u8>> {
    let mut chunk = [0u8; 4096];
    loop {
        if buf.len() >= 5 {
            let len = usize::from(u16::from_be_bytes([buf[3], buf[4]]));
            if buf[0] != 0x16 || len > MAX_RECORD {
                return None;
            }
            if buf.len() >= 5 + len {
                // Anything after the first record waits for the copy: keep it, in order.
                return Some(buf);
            }
        }
        let n = child.read(&mut chunk).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
}

/// The one `host_name` of a ClientHello's `server_name` extension, when the first record holds
/// the whole ClientHello, it names exactly one host, and it carries no Encrypted Client Hello;
/// else `None`.
fn server_name(record: &[u8]) -> Option<&[u8]> {
    let len = usize::from(u16::from_be_bytes([*record.get(3)?, *record.get(4)?]));
    let body = record.get(5..5 + len)?;
    let mut r = Reader(body);
    if r.u8()? != 1 {
        return None;
    }
    let hello_len = r.u24()?;
    let hello = r.take(hello_len)?;
    let mut r = Reader(hello);
    r.take(2 + 32)?;
    let session = usize::from(r.u8()?);
    r.take(session)?;
    let suites = usize::from(r.u16()?);
    r.take(suites)?;
    let compression = usize::from(r.u8()?);
    r.take(compression)?;
    let extensions = usize::from(r.u16()?);
    let mut r = Reader(r.take(extensions)?);
    let mut name = None;
    while !r.0.is_empty() {
        let kind = r.u16()?;
        let data_len = usize::from(r.u16()?);
        let data = r.take(data_len)?;
        match kind {
            EXT_ENCRYPTED_CLIENT_HELLO => return None,
            EXT_SERVER_NAME => {
                if name.is_some() {
                    return None;
                }
                let mut d = Reader(data);
                let list = usize::from(d.u16()?);
                let mut l = Reader(d.take(list)?);
                if l.u8()? != 0 {
                    return None;
                }
                let host_len = usize::from(l.u16()?);
                let host = l.take(host_len)?;
                if !l.0.is_empty() || !d.0.is_empty() {
                    return None;
                }
                name = Some(host);
            }
            _ => {}
        }
    }
    name
}

/// Reads big-endian fields off the front of a byte slice.
struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        if self.0.len() < n {
            return None;
        }
        let (head, rest) = self.0.split_at(n);
        self.0 = rest;
        Some(head)
    }
    fn u8(&mut self) -> Option<u8> {
        Some(self.take(1)?[0])
    }
    fn u16(&mut self) -> Option<u16> {
        let b = self.take(2)?;
        Some(u16::from_be_bytes([b[0], b[1]]))
    }
    fn u24(&mut self) -> Option<usize> {
        let b = self.take(3)?;
        Some(usize::from(b[0]) << 16 | usize::from(b[1]) << 8 | usize::from(b[2]))
    }
}
