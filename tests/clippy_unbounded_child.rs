//! kureha#63: clippy refuses a call that runs or waits for a child process with no deadline.
//! CI runs `cargo clippy --locked --all-targets -- -D warnings`, so a `disallowed-methods` entry
//! in `clippy.toml` is what stops the next unbounded run. That a direct `Command::output()`
//! really fails is shown by that CI step; this test holds the list.

const CALLS: [&str; 6] = [
    "std::process::Command::output",
    "std::process::Command::status",
    "std::process::Child::wait_with_output",
    "tokio::process::Command::output",
    "tokio::process::Command::status",
    "tokio::process::Child::wait_with_output",
];

#[test]
fn clippy_toml_disallows_every_call_that_waits_for_a_child_without_a_deadline() {
    let text = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/clippy.toml"))
        .expect("clippy.toml must exist at the crate root");
    assert!(
        text.contains("disallowed-methods"),
        "clippy.toml has no disallowed-methods list"
    );
    for call in CALLS {
        assert!(
            text.contains(&format!("\"{call}\"")),
            "{call} is not listed in clippy.toml"
        );
    }
}
