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
use std::os::unix::process::CommandExt;
use std::process::Command;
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

/// The probe: a child that makes the same user and network namespace the bound does, then
/// runs `true`. `forced` makes it report a refusal without trying.
pub fn probe_with(forced: bool) -> Probe {
    if forced {
        return Probe::Refused(format!("forced by {FORCE_REFUSED}=1"));
    }
    // A test fixture: a bounded child that runs `true`, not product code (kureha#63).
    #[allow(clippy::disallowed_methods)]
    let mut child = Command::new("true");
    // SAFETY: the closure makes one system call and nothing else, between fork and exec.
    unsafe {
        child.pre_exec(|| {
            if libc::unshare(libc::CLONE_NEWUSER | libc::CLONE_NEWNET) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    // `true` ends at once, or the spawn fails before it runs.
    #[allow(clippy::disallowed_methods)]
    let status = child.status();
    classify(status.map(|_| ()))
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
pub fn namespace_gate(test: &str) -> bool {
    let ci = std::env::var_os("CI").is_some_and(|v| !v.is_empty());
    match decide(probe_once(), ci) {
        Gate::Run => true,
        Gate::NotRun(why) => {
            // Written to the real stderr, not through `eprintln!`, which the harness captures.
            let _ = writeln!(std::io::stderr(), "NOT RUN {test}: {why}");
            false
        }
        Gate::Fail(why) => panic!("{test} cannot be left out in CI: {why}"),
    }
}
