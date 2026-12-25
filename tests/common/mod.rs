//! kureha#202: a test that needs a user and network namespace asks `namespace_gate` first.
//!
//! Where the host refuses to make a namespace (the permission error of creating it), the test
//! reports itself as not run, with that reason, and returns. Where `CI` is set the same refusal
//! is a failure, so the isolation tests can never be left out there unseen. Any other fault of
//! the probe lets the test run, so it fails as it always did.
//!
//! Rust's test harness has no runtime skip on stable: a test that returns here is counted as
//! passed; the `NOT RUN` line it writes to the real stderr is the report.
#![allow(dead_code)]

use std::io::Write;
use std::sync::OnceLock;

/// Set to `1` to make the probe report a refusal, to see the not-run line on a host that can
/// make a namespace.
pub const FORCE_REFUSED: &str = "KUREHA_TEST_NO_NAMESPACE";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Probe {
    /// A namespace could be made.
    Made,
    /// The host refused to make one (EPERM or EACCES), with the system's words.
    Refused(String),
    /// The probe failed for another reason; it says nothing about namespaces.
    Other(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Gate {
    Run,
    NotRun(String),
    Fail(String),
}

/// Sorts the error of the probe's spawn: only a permission error is a refusal.
pub fn classify(spawn: Result<(), std::io::Error>) -> Probe {
    match spawn {
        Ok(()) => Probe::Made,
        Err(e) => match e.raw_os_error() {
            Some(code) if code == libc::EPERM || code == libc::EACCES => {
                Probe::Refused(format!("the host refused to make a namespace: {e}"))
            }
            _ => Probe::Other(e.to_string()),
        },
    }
}

/// The probe: a forked child that makes the same user and network namespace the bound does and
/// ends with the error number of that one call, so a fault of anything else (a missing program,
/// a failed fork) is never read as a refusal. `forced` reports a refusal without trying.
pub fn probe_with(forced: bool) -> Probe {
    if forced {
        return Probe::Refused(format!("forced by {FORCE_REFUSED}=1"));
    }
    probe()
}

/// Only Linux has these namespaces; elsewhere `namespace_gate` does not ask.
#[cfg(not(target_os = "linux"))]
fn probe() -> Probe {
    Probe::Other("this system has no such namespaces".to_string())
}

#[cfg(target_os = "linux")]
fn probe() -> Probe {
    // SAFETY: the child makes only async-signal-safe calls (`unshare`, `_exit`) after the fork;
    // the parent waits for that child and nothing else.
    let code = unsafe {
        let pid = libc::fork();
        if pid < 0 {
            return Probe::Other(std::io::Error::last_os_error().to_string());
        }
        if pid == 0 {
            let failed = libc::unshare(libc::CLONE_NEWUSER | libc::CLONE_NEWNET) != 0;
            let errno = *libc::__errno_location();
            libc::_exit(if failed { errno.clamp(1, 255) } else { 0 });
        }
        let mut status = 0;
        if libc::waitpid(pid, &mut status, 0) != pid || !libc::WIFEXITED(status) {
            return Probe::Other("the probe child did not end normally".to_string());
        }
        libc::WEXITSTATUS(status)
    };
    classify(if code == 0 {
        Ok(())
    } else {
        Err(std::io::Error::from_raw_os_error(code))
    })
}

/// `CI` counts as set when it exists, even empty.
pub fn ci_set(value: Option<&std::ffi::OsStr>) -> bool {
    value.is_some()
}

/// What the test does with the probe's answer.
pub fn decide(probe: &Probe, ci: bool) -> Gate {
    match probe {
        Probe::Refused(why) if ci => Gate::Fail(why.clone()),
        Probe::Refused(why) => Gate::NotRun(why.clone()),
        Probe::Made | Probe::Other(_) => Gate::Run,
    }
}

fn probe_once() -> &'static Probe {
    static PROBE: OnceLock<Probe> = OnceLock::new();
    PROBE.get_or_init(|| probe_with(std::env::var(FORCE_REFUSED).is_ok_and(|v| v == "1")))
}

/// `true` when the test goes on. `false` after it wrote its `NOT RUN` line; a panic in CI.
/// On a system other than Linux it is never run, in CI either: there is nothing to run.
pub fn namespace_gate(test: &str) -> bool {
    if !cfg!(target_os = "linux") {
        let _ = writeln!(
            std::io::stderr(),
            "NOT RUN {test}: the network bound of this test is Linux only"
        );
        return false;
    }
    answer(test, probe_once())
}

// kureha#343: the same for `sandbox-exec`, which macOS refuses inside a sandbox. A test that
// needs it to start a program asks `sandbox_gate` first.

/// Set to `1` to make the probe of `sandbox-exec` report a refusal.
pub const FORCE_SANDBOX_REFUSED: &str = "KUREHA_TEST_NO_SANDBOX";

/// Sorts what came of starting a program under `sandbox-exec`: only a permission error, of the
/// start or of applying the profile, is a refusal.
pub fn classify_sandbox(run: Result<std::process::Output, std::io::Error>) -> Probe {
    let refused =
        |why: &str| Probe::Refused(format!("the host refused to start sandbox-exec: {why}"));
    match run {
        Ok(out) if out.status.success() => Probe::Made,
        Ok(out) => {
            let said = String::from_utf8_lossy(&out.stderr);
            if said.contains("sandbox_apply: Operation not permitted") {
                refused(said.trim())
            } else {
                Probe::Other(format!("{}: {}", out.status, said.trim()))
            }
        }
        Err(e) => match e.raw_os_error() {
            Some(code) if code == libc::EPERM || code == libc::EACCES => refused(&e.to_string()),
            _ => Probe::Other(e.to_string()),
        },
    }
}

/// The probe: `sandbox-exec` with a profile that allows everything, running a program that does
/// nothing. `forced` reports a refusal without trying.
pub fn sandbox_probe_with(forced: bool) -> Probe {
    if forced {
        return Probe::Refused(format!("forced by {FORCE_SANDBOX_REFUSED}=1"));
    }
    sandbox_probe()
}

/// Only macOS has `sandbox-exec`; elsewhere `sandbox_gate` does not ask.
#[cfg(not(target_os = "macos"))]
fn sandbox_probe() -> Probe {
    Probe::Other("this system has no sandbox-exec".to_string())
}

#[cfg(target_os = "macos")]
fn sandbox_probe() -> Probe {
    // The program does nothing and ends by itself.
    #[allow(clippy::disallowed_methods)]
    let run = std::process::Command::new("/usr/bin/sandbox-exec")
        .args(["-p", "(version 1)(allow default)", "--", "/usr/bin/true"])
        .output();
    classify_sandbox(run)
}

/// `true` when the test goes on. `false` after it wrote its `NOT RUN` line; a panic in CI. On a
/// system other than macOS the test always goes on: it isolates in that system's own way.
pub fn sandbox_gate(test: &str) -> bool {
    static PROBE: OnceLock<Probe> = OnceLock::new();
    if !cfg!(target_os = "macos") {
        return true;
    }
    let probe = PROBE.get_or_init(|| {
        sandbox_probe_with(std::env::var(FORCE_SANDBOX_REFUSED).is_ok_and(|v| v == "1"))
    });
    answer(test, probe)
}

/// What a gate does with its probe's answer.
fn answer(test: &str, probe: &Probe) -> bool {
    let ci = ci_set(std::env::var_os("CI").as_deref());
    match decide(probe, ci) {
        Gate::Run => true,
        Gate::NotRun(why) => {
            // Written to the real stderr, not through `eprintln!`, which the harness captures.
            let _ = writeln!(std::io::stderr(), "NOT RUN {test}: {why}");
            false
        }
        Gate::Fail(why) => panic!("{test} cannot be left out in CI: {why}"),
    }
}

/// Whether a process is ended: no /proc entry, or a zombie (Z) or dead (X) one.
#[cfg(target_os = "linux")]
pub fn process_ended(pid: i32) -> bool {
    match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Err(_) => true,
        Ok(stat) => {
            let state = stat
                .rfind(')')
                .and_then(|i| stat[i + 1..].trim_start().chars().next());
            matches!(state, Some('Z') | Some('X'))
        }
    }
}

/// Whether a process is ended: `ps` lists none, or a zombie (Z). An answer of `ps` that says
/// neither is a panic, so that a test never passes by not looking.
#[cfg(not(target_os = "linux"))]
pub fn process_ended(pid: i32) -> bool {
    // `ps` prints one line about one process and ends.
    #[allow(clippy::disallowed_methods)]
    let out = std::process::Command::new("/bin/ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()
        .expect("ps starts");
    let state = String::from_utf8_lossy(&out.stdout).trim().to_string();
    match (out.status.code(), state.chars().next()) {
        (Some(1), None) => true,
        (Some(0), Some(first)) => first == 'Z',
        _ => panic!("ps answered {out:?}"),
    }
}
