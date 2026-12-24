//! kureha#202: the isolation tests report themselves as not run where the host refuses to make a
//! namespace, fail in CI, and run (and fail as always) on any other probe fault.

mod common;

use common::{Gate, Probe, classify, decide, probe_with};
use std::io::Error;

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
