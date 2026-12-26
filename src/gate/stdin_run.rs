//! One command with a text on its stdin, a deadline and a bound on each output (kureha#318).
//!
//! `screen::Run` gives no stdin and reads both outputs without a bound. This runner is for a
//! command that is handed a text: it knows neither who the command is nor what it prints.
//!
//! The one thing a caller must be able to tell is whether the command ran at all. So everything
//! that can fail here is done before it is started, [`start`] fails only when nothing ran, and the
//! caller's `may` is asked immediately before each attempt.

use crate::screen::{has_exited, kill_group};
use std::io::{ErrorKind, Read, Write};
use std::os::unix::process::CommandExt;
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender};
use std::time::{Duration, Instant};

/// How long a busy program file is tried again. A caller may hold a lock a stop waits for.
const BUSY: Duration = Duration::from_secs(1);

/// Why the command did not run.
#[derive(Debug)]
pub enum NotStarted {
    /// `may` said no.
    Held,
    Failed(std::io::Error),
}

/// How a command that ran ended.
#[derive(Debug)]
pub enum Finished {
    Ended(Ended),
    /// One output was longer than the bound; the group was killed at once.
    TooMuch,
    /// The deadline passed; the group was killed, and whatever came late is not used.
    TimedOut,
}

#[derive(Debug)]
pub struct Ended {
    pub status: ExitStatus,
    pub out: Vec<u8>,
    pub err: Vec<u8>,
    /// Every byte was written to the command's stdin. It may still not have read them.
    pub wrote: bool,
}

/// A command started in a process group of its own.
pub struct Running {
    child: Child,
    said: Receiver<Said>,
    end: Instant,
}

enum Said {
    Out(Vec<u8>),
    Err(Vec<u8>),
    TooMuch,
    Wrote(bool),
}

/// What the threads have said so far.
#[derive(Default)]
struct Got {
    out: Option<Vec<u8>>,
    err: Option<Vec<u8>>,
    wrote: bool,
}

impl Got {
    /// `false` when an output was longer than the bound.
    fn take(&mut self, said: Said) -> bool {
        match said {
            Said::Out(bytes) => self.out = Some(bytes),
            Said::Err(bytes) => self.err = Some(bytes),
            Said::Wrote(all) => self.wrote = all,
            Said::TooMuch => return false,
        }
        true
    }
}

/// Starts `command` and hands it `bytes`, to end by `end` with at most `most` bytes in each output.
/// `may` is asked immediately before each attempt. An error means that nothing ran.
pub fn start(
    command: &mut Command,
    bytes: Vec<u8>,
    end: Instant,
    most: usize,
    may: &mut dyn FnMut() -> bool,
) -> Result<Running, NotStarted> {
    command
        .process_group(0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // The threads are there before the command: one that cannot be made must not leave a command
    // running that the caller takes for not started. None is joined: one that a process outside the
    // group keeps blocked must not hold the caller.
    let (tx, said) = mpsc::channel();
    let to_stdin = writer(bytes, tx.clone()).map_err(NotStarted::Failed)?;
    let from_out = reader(most, tx.clone(), Said::Out).map_err(NotStarted::Failed)?;
    let from_err = reader(most, tx, Said::Err).map_err(NotStarted::Failed)?;
    let busy_until = end.min(Instant::now() + BUSY);
    let mut child = loop {
        if !may() {
            return Err(NotStarted::Held);
        }
        match command.spawn() {
            Ok(child) => break child,
            // A program being written or replaced is "text file busy" for a moment.
            Err(e) if e.raw_os_error() == Some(libc::ETXTBSY) && Instant::now() < busy_until => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(e) => return Err(NotStarted::Failed(e)),
        }
    };
    // Each thread waits for its pipe, and each pipe was asked for above.
    if let Some(pipe) = child.stdin.take() {
        let _ = to_stdin.send(pipe);
    }
    if let Some(pipe) = child.stdout.take() {
        let _ = from_out.send(pipe);
    }
    if let Some(pipe) = child.stderr.take() {
        let _ = from_err.send(pipe);
    }
    Ok(Running { child, said, end })
}

/// A thread that writes `bytes` to the pipe it is sent and closes it.
fn writer(bytes: Vec<u8>, tx: Sender<Said>) -> std::io::Result<SyncSender<ChildStdin>> {
    let (give, pipe) = mpsc::sync_channel::<ChildStdin>(1);
    std::thread::Builder::new().spawn(move || {
        let Ok(mut pipe) = pipe.recv() else { return };
        // A command may end without reading: a closed pipe is no fault of the run.
        let wrote = pipe.write_all(&bytes).is_ok();
        drop(pipe);
        let _ = tx.send(Said::Wrote(wrote));
    })?;
    Ok(give)
}

/// A thread that reads the pipe it is sent, at most `most` bytes and one more.
fn reader<R: Read + Send + 'static>(
    most: usize,
    tx: Sender<Said>,
    of: fn(Vec<u8>) -> Said,
) -> std::io::Result<SyncSender<R>> {
    let (give, pipe) = mpsc::sync_channel::<R>(1);
    std::thread::Builder::new().spawn(move || {
        let Ok(mut pipe) = pipe.recv() else { return };
        let mut bytes = Vec::new();
        let mut part = [0; 8192];
        loop {
            match pipe.read(&mut part) {
                Ok(0) => break,
                Ok(n) => bytes.extend_from_slice(&part[..n]),
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(_) => break,
            }
            if bytes.len() > most {
                let _ = tx.send(Said::TooMuch);
                return;
            }
        }
        let _ = tx.send(of(bytes));
    })?;
    Ok(give)
}

impl Running {
    /// Waits for the end of the command, its deadline or one byte too many, whichever is first.
    pub fn finish(mut self) -> std::io::Result<Finished> {
        let mut got = Got::default();
        // The deadline is checked before an exit is accepted. The exit is only observed (not
        // reaped) until the group has been killed, so the group id cannot have been reused.
        while !has_exited(&self.child) || Instant::now() >= self.end {
            if Instant::now() >= self.end {
                return self.kill(Finished::TimedOut);
            }
            while let Ok(said) = self.said.try_recv() {
                if !got.take(said) {
                    return self.kill(Finished::TooMuch);
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        // A descendant of the group may still hold the pipes: end it, then reap the leader.
        kill_group(&self.child);
        let status = self.child.wait()?;
        // The senders are gone once all three have said what they had to.
        loop {
            let left = self.end.saturating_duration_since(Instant::now());
            match self.said.recv_timeout(left) {
                Ok(said) => {
                    if !got.take(said) {
                        return Ok(Finished::TooMuch);
                    }
                }
                Err(RecvTimeoutError::Disconnected) => break,
                // Both outputs are whole; only a process outside the group still holds the stdin.
                Err(RecvTimeoutError::Timeout) if got.out.is_some() && got.err.is_some() => break,
                Err(RecvTimeoutError::Timeout) => return Ok(Finished::TimedOut),
            }
        }
        let (Some(out), Some(err)) = (got.out, got.err) else {
            return Err(std::io::Error::other("an output was not read"));
        };
        Ok(Finished::Ended(Ended {
            status,
            out,
            err,
            wrote: got.wrote,
        }))
    }

    fn kill(&mut self, came: Finished) -> std::io::Result<Finished> {
        kill_group(&self.child);
        let _ = self.child.wait();
        Ok(came)
    }
}
