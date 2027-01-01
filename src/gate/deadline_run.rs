//! One command run to its deadline, in a process group of its own, with no stdin and its output
//! collected. It knows neither who the command is nor what it prints. A command that is handed a
//! text, or whose output is bounded, goes by `stdin_run.rs`.

use std::io::Read;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// How a command that ended before its deadline ended.
pub(crate) struct Ended {
    pub(crate) status: ExitStatus,
    pub(crate) out: Vec<u8>,
    pub(crate) err: Vec<u8>,
}

/// A command started in a process group of its own, which is killed and reaped at `end`.
pub(crate) struct Run {
    child: Child,
    pipes: mpsc::Receiver<(Pipe, Vec<u8>)>,
    end: Instant,
}

impl Run {
    /// Starts `command` with its output collected; an error means that it did not start.
    pub(crate) fn start(command: &mut Command, end: Instant) -> std::io::Result<Run> {
        let mut child = command
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let (tx, pipes) = mpsc::channel();
        // Not joined: a reader that a leftover descendant keeps blocked must not hold us.
        fn collect<R: Read + Send + 'static>(
            which: Pipe,
            pipe: Option<R>,
            tx: mpsc::Sender<(Pipe, Vec<u8>)>,
        ) {
            std::thread::spawn(move || {
                let mut bytes = Vec::new();
                if let Some(mut pipe) = pipe {
                    let _ = pipe.read_to_end(&mut bytes);
                }
                let _ = tx.send((which, bytes));
            });
        }
        collect(Pipe::Out, child.stdout.take(), tx.clone());
        collect(Pipe::Err, child.stderr.take(), tx);
        Ok(Run { child, pipes, end })
    }

    /// Waits for its end; `None` when the deadline passed first, whatever came late.
    pub(crate) fn finish(mut self) -> std::io::Result<Option<Ended>> {
        // The deadline is checked before an exit is accepted, so a child that finished after it
        // is late. The exit is only observed (not reaped) until its group has been killed, so
        // the group id cannot have been reused.
        loop {
            if Instant::now() >= self.end {
                kill_group(&self.child);
                let _ = self.child.wait();
                return Ok(None);
            }
            if exit_seen(&self.child)? {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        // A descendant of the group may still hold the pipes: end it, then reap the leader.
        kill_group(&self.child);
        let status = self.child.wait()?;
        let (mut out, mut err) = (None, None);
        while out.is_none() || err.is_none() {
            let left = self.end.saturating_duration_since(Instant::now());
            match self.pipes.recv_timeout(left) {
                Ok((Pipe::Out, bytes)) => out = Some(bytes),
                Ok((Pipe::Err, bytes)) => err = Some(bytes),
                Err(_) => return Ok(None),
            }
        }
        if Instant::now() > self.end {
            return Ok(None);
        }
        Ok(Some(Ended {
            status,
            out: out.unwrap_or_default(),
            err: err.unwrap_or_default(),
        }))
    }
}

#[derive(Clone, Copy)]
enum Pipe {
    Out,
    Err,
}

/// Whether the child has exited, without reaping it (it stays a zombie until `wait`). An error means
/// that it is not our child any more: its id may be another's, so its group may not be signalled.
pub(crate) fn exit_seen(child: &std::process::Child) -> std::io::Result<bool> {
    loop {
        // SAFETY: `info` is zeroed and only written by waitid; WNOWAIT leaves the child unreaped.
        let (rc, pid) = unsafe {
            let mut info: libc::siginfo_t = std::mem::zeroed();
            let rc = libc::waitid(
                libc::P_PID,
                child.id() as libc::id_t,
                &mut info,
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            );
            (rc, info.si_pid())
        };
        if rc == 0 {
            return Ok(pid != 0);
        }
        let e = std::io::Error::last_os_error();
        if e.kind() != std::io::ErrorKind::Interrupted {
            return Err(e);
        }
    }
}

/// SIGKILLs the process group of an unreaped leader. A pid below 2 names the caller's own group
/// or init, so it is refused.
pub(crate) fn kill_group(child: &std::process::Child) {
    let Ok(pgid) = i32::try_from(child.id()) else {
        return;
    };
    if pgid < 2 {
        return;
    }
    // SAFETY: killpg has no memory effects. The group exists as long as a member lives, so a
    // reused id can only be reached after the whole group is gone.
    unsafe {
        libc::killpg(pgid, libc::SIGKILL);
    }
}
