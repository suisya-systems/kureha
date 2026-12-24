//! `kureha doctor`'s question to a page port that is taken (kureha#261): what holds it. It takes a
//! port number alone and builds the address on the loopback itself, so it reaches no other host.
//! It sends a request with no token, which a page refuses and writes nothing about.

use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::time::{Duration, Instant};

/// What holds a page's port.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Held {
    Free,
    /// It answers as the page itself does: this kureha, or another one.
    Kureha,
    /// It did not answer in time.
    Silent,
    Other,
}

/// The longest a port is asked what it is, connection and answer together.
const ASK_LIMIT: Duration = Duration::from_secs(2);
/// The most of an answer that is read.
const ASK_BYTES: usize = 16 * 1024;

/// Asks the holder of `port` and compares its answer with `refusal`, the body of that page's.
pub(crate) fn ask(port: u16, refusal: &str) -> Held {
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let end = Instant::now() + ASK_LIMIT;
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, ASK_LIMIT) else {
        return Held::Silent;
    };
    let request = format!("GET / HTTP/1.1\r\nHost: {addr}\r\n\r\n");
    if stream.set_write_timeout(Some(ASK_LIMIT)).is_err()
        || stream.write_all(request.as_bytes()).is_err()
    {
        return Held::Other;
    }
    let mut answer = Vec::new();
    let mut chunk = [0u8; 1024];
    // A page closes its connection after the answer: one that answered and keeps it open is not one.
    let late = |answer: &[u8]| {
        if answer.is_empty() {
            Held::Silent
        } else {
            Held::Other
        }
    };
    while answer.len() < ASK_BYTES {
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() || stream.set_read_timeout(Some(left)).is_err() {
            return late(&answer);
        }
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => answer.extend_from_slice(&chunk[..n]),
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                return late(&answer);
            }
            Err(_) => return Held::Other,
        }
    }
    let answer = String::from_utf8_lossy(&answer);
    let refused = answer.starts_with("HTTP/1.1 403")
        && answer
            .split_once("\r\n\r\n")
            .is_some_and(|(_, body)| body == refusal);
    if refused { Held::Kureha } else { Held::Other }
}
