//! kureha#202: the isolation tests report themselves as not run where the host refuses to make a
//! namespace, fail in CI, and run (and fail as always) on any other probe fault.

mod common;

use common::{Gate, Probe, classify, classify_sandbox, decide, probe_with, sandbox_probe_with};
use std::io::Error;
use std::os::unix::process::ExitStatusExt;
use std::process::{ExitStatus, Output};

fn refused() -> Probe {
    classify(Err(Error::from_raw_os_error(libc::EPERM)))
}

#[test]
fn a_refusal_to_make_the_namespace_is_not_run_locally_with_its_reason() {
    match decide(&refused(), false) {
        Gate::NotRun(why) => assert!(why.contains("refused"), "{why}"),
        other => panic!("{other:?}"),
    }
    assert!(matches!(
        classify(Err(Error::from_raw_os_error(libc::EACCES))),
        Probe::Refused(_)
    ));
}

#[test]
fn the_same_refusal_in_ci_is_a_failure() {
    assert!(matches!(decide(&refused(), true), Gate::Fail(_)));
}

#[test]
fn another_fault_of_the_probe_lets_the_test_run() {
    let other = classify(Err(Error::from_raw_os_error(libc::EINVAL)));
    assert!(matches!(other, Probe::Other(_)), "{other:?}");
    assert_eq!(decide(&other, false), Gate::Run);
    assert_eq!(decide(&other, true), Gate::Run);
    let unknown = classify(Err(Error::other("no code")));
    assert_eq!(decide(&unknown, false), Gate::Run);
}

#[test]
fn a_namespace_that_could_be_made_runs_the_test() {
    assert_eq!(classify(Ok(())), Probe::Made);
    assert_eq!(decide(&Probe::Made, false), Gate::Run);
    assert_eq!(decide(&Probe::Made, true), Gate::Run);
}

#[test]
fn a_set_ci_variable_counts_even_when_empty() {
    use std::ffi::OsStr;
    assert!(!common::ci_set(None));
    assert!(common::ci_set(Some(OsStr::new(""))));
    assert!(common::ci_set(Some(OsStr::new("true"))));
}

#[test]
fn the_real_probe_ends_in_a_known_outcome_and_its_refusal_is_the_unshare_call() {
    // Whatever the host, the probe answers; a refusal is never a fault of anything but unshare.
    // Only Linux has these namespaces: elsewhere the answer is fixed.
    let probe = probe_with(false);
    if cfg!(target_os = "linux") {
        match probe {
            Probe::Made | Probe::Refused(_) => {}
            Probe::Other(why) => panic!("the probe itself failed: {why}"),
        }
    } else {
        let none = "this system has no such namespaces".to_string();
        assert_eq!(probe, Probe::Other(none));
    }
}

#[test]
fn the_forcing_setting_makes_the_probe_report_a_refusal() {
    assert!(matches!(probe_with(true), Probe::Refused(_)));
}

// kureha#343: the same of the `sandbox-exec` probe.

/// A run that ended with `code` and said `said`.
fn run(code: i32, said: &str) -> Result<Output, Error> {
    Ok(Output {
        status: ExitStatus::from_raw(code << 8),
        stdout: Vec::new(),
        stderr: said.into(),
    })
}

#[test]
fn a_refused_sandbox_exec_is_not_run_locally_and_a_failure_in_ci() {
    let refused = classify_sandbox(run(
        71,
        "sandbox-exec: sandbox_apply: Operation not permitted\n",
    ));
    match decide(&refused, false) {
        Gate::NotRun(why) => assert!(why.contains("sandbox_apply"), "{why}"),
        other => panic!("{other:?}"),
    }
    assert!(matches!(decide(&refused, true), Gate::Fail(_)));
    for errno in [libc::EPERM, libc::EACCES] {
        let start = classify_sandbox(Err(Error::from_raw_os_error(errno)));
        assert!(matches!(start, Probe::Refused(_)), "{start:?}");
    }
    assert!(matches!(sandbox_probe_with(true), Probe::Refused(_)));
}

#[test]
fn another_fault_of_sandbox_exec_lets_the_test_run() {
    assert_eq!(classify_sandbox(run(0, "")), Probe::Made);
    for fault in [
        run(65, "sandbox-exec: a profile it cannot read\n"),
        run(
            71,
            "sandbox-exec: execvp() failed: Operation not permitted\n",
        ),
        Err(Error::from_raw_os_error(libc::ENOENT)),
    ] {
        let other = classify_sandbox(fault);
        assert!(matches!(other, Probe::Other(_)), "{other:?}");
        assert_eq!(decide(&other, true), Gate::Run);
    }
}

#[test]
fn the_real_sandbox_probe_ends_in_a_known_outcome() {
    let probe = sandbox_probe_with(false);
    if cfg!(target_os = "macos") {
        match probe {
            Probe::Made | Probe::Refused(_) => {}
            Probe::Other(why) => panic!("the probe itself failed: {why}"),
        }
    } else {
        let none = "this system has no sandbox-exec".to_string();
        assert_eq!(probe, Probe::Other(none));
    }
}
