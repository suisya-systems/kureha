//! kureha#343: every test that needs `sandbox-exec` asks `common::sandbox_gate` first, so that
//! where macOS refuses it the test reports itself as not run, and in CI it fails.
//!
//! The first part reads the sources, the same on every system. The second runs the gate itself in a
//! process of its own, with the refusal forced.

mod common;

use std::io::Write;
use std::path::Path;
use std::process::{Command, Output};

/// The tests that need `sandbox-exec` to start a program.
const GATED: [(&str, &str); 39] = [
    (
        "src/bot/isolate_macos.rs",
        "the_person_key_is_held_with_its_folder_alone_and_not_without",
    ),
    ("tests/bot.rs", "child_reading_the_db_path_is_refused"),
    (
        "tests/desk_folder_early.rs",
        "a_child_cannot_read_the_folder_of_a_start_that_stopped_early",
    ),
    (
        "tests/desk_folder_early.rs",
        "a_link_turned_before_and_after_a_start_that_stopped_opens_no_folder",
    ),
    (
        "tests/desk_folder_early.rs",
        "the_home_is_not_written_while_the_settings_do_not_say_which_it_is",
    ),
    (
        "tests/desk_folder.rs",
        "a_child_cannot_read_the_folder_now_later_or_once_the_settings_are_gone",
    ),
    (
        "tests/desk_folder.rs",
        "a_folder_reached_by_a_link_is_refused_where_it_led_and_where_it_leads",
    ),
    (
        "tests/desk_folder.rs",
        "a_folder_made_after_the_start_is_refused",
    ),
    (
        "tests/desk_folder.rs",
        "a_folder_is_written_once_and_two_names_in_it_do_not_stop_the_start",
    ),
    (
        "tests/desk_folder.rs",
        "a_start_with_the_setting_put_right_works_after_one_that_was_refused",
    ),
    (
        "tests/desk_folder.rs",
        "a_folder_whose_name_outside_is_gone_stays_refused_without_the_settings",
    ),
    (
        "tests/isolate_macos.rs",
        "the_child_is_refused_the_protected_files_and_every_write_outside_its_folder",
    ),
    (
        "tests/isolate_macos.rs",
        "launchd_makes_no_copy_of_the_db_for_the_child",
    ),
    (
        "tests/isolate_macos.rs",
        "the_child_is_refused_the_arguments_of_a_process_outside",
    ),
    (
        "tests/isolate_macos.rs",
        "a_second_hard_link_stops_the_start_in_japanese",
    ),
    (
        "tests/isolate_macos.rs",
        "the_bounded_child_reaches_only_the_relay",
    ),
    (
        "tests/isolate_macos.rs",
        "a_relay_ends_with_its_child_and_the_next_child_gets_another_word",
    ),
    (
        "tests/isolate_macos.rs",
        "a_failed_call_names_the_host_its_relay_refused",
    ),
    (
        "tests/isolate_macos.rs",
        "a_child_that_joined_another_group_is_refused_that_process_arguments",
    ),
    (
        "tests/isolate_macos.rs",
        "a_bound_without_the_isolation_starts_nothing",
    ),
    (
        "tests/isolate_macos.rs",
        "a_connected_socket_is_not_handed_down_to_the_bounded_child",
    ),
    (
        "tests/isolate_macos.rs",
        "a_bound_that_cannot_be_applied_stops_the_start_in_japanese",
    ),
    (
        "tests/isolate_macos.rs",
        "a_real_model_answers_under_the_bound",
    ),
    (
        "tests/makiba_keys.rs",
        "a_model_child_cannot_read_a_makiba_key_made_before_or_after_the_start",
    ),
    (
        "tests/makiba_keys_made_later.rs",
        "a_key_made_in_the_place_of_a_folder_is_refused",
    ),
    (
        "tests/makiba_keys_made_later.rs",
        "a_key_made_in_another_letter_case_is_refused",
    ),
    (
        "tests/makiba_keys_made_later.rs",
        "names_like_an_ascii_keys_stay_readable",
    ),
    (
        "tests/makiba_keys_made_later.rs",
        "a_key_with_a_name_outside_ascii_is_refused_however_it_is_made",
    ),
    (
        "tests/makiba_keys_made_later.rs",
        "a_key_folder_this_user_may_not_enter_does_not_stop_the_start",
    ),
    (
        "tests/model_writes.rs",
        "model_child_writes_only_its_own_folder",
    ),
    (
        "tests/model_writes.rs",
        "two_isolations_in_one_process_keep_their_own_roots",
    ),
    (
        "tests/model_writes.rs",
        "model_env_passes_the_named_variables",
    ),
    (
        "tests/no_model_child.rs",
        "each_reason_files_can_make_gives_a_bot_with_that_reason_and_the_person_key",
    ),
    (
        "tests/no_model_child.rs",
        "a_folder_of_the_record_that_leads_elsewhere_has_a_reason_of_its_own",
    ),
    (
        "tests/no_model_child.rs",
        "the_models_command_in_the_folder_is_one_reason_before_it_is_recorded_and_another_after",
    ),
    (
        "tests/no_model_child.rs",
        "a_folder_at_a_name_the_starts_own_folders_take_keeps_its_files",
    ),
    (
        "tests/no_model_child.rs",
        "a_start_that_fails_without_the_folder_too_gives_no_bot",
    ),
    (
        "tests/no_model_start.rs",
        "a_start_with_no_folder_goes_past_the_isolation_with_no_model",
    ),
    (
        "tests/release_check.rs",
        "the_built_program_passes_the_release_check",
    ),
];

/// Where nearly every test needs the sandbox: the file, and the line its tests follow.
const SANDBOXED: [(&str, &str); 3] = [
    ("tests/isolate_macos.rs", "\nmod macos {"),
    ("tests/makiba_keys_made_later.rs", ""),
    ("tests/model_writes.rs", ""),
];

/// The tests of [`SANDBOXED`] that start no sandbox of their own.
const UNGATED: [&str; 3] = [
    "model_env_refuses_kurehas_own_names_in_japanese",
    "ask_for_arguments",
    "act_as_the_model",
];

fn source(path: &str) -> String {
    let at = Path::new(env!("CARGO_MANIFEST_DIR")).join(path);
    std::fs::read_to_string(&at).unwrap_or_else(|e| panic!("{path}: {e}"))
}

/// Whether the body of `fn name` begins, after any `use`, with the gate under its own name and an
/// early return.
fn gated(source: &str, path: &str, name: &str) -> bool {
    let mark = format!("fn {name}(");
    if source.matches(&mark).count() != 1 {
        return false;
    }
    let after = source.split_once(&mark).unwrap().1;
    let Some((_, mut body)) = after.split_once('{') else {
        return false;
    };
    loop {
        body = body.trim_start();
        match body.strip_prefix("use ").and_then(|b| b.split_once(';')) {
            Some((_, rest)) => body = rest,
            None => break,
        }
    }
    let body: String = body.split_whitespace().collect();
    let module = if path.starts_with("src/") {
        "super::common"
    } else {
        "common"
    };
    let call = format!("if!{module}::sandbox_gate(\"{name}\"");
    body.strip_prefix(&call)
        .is_some_and(|rest| rest.starts_with("){return;}") || rest.starts_with(",){return;}"))
}

/// The names of the test functions of `source`.
fn tests_of(source: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut marked = false;
    for line in source.lines().map(str::trim) {
        if line.starts_with("#[test]") || line.starts_with("#[tokio::test") {
            marked = true;
        } else if marked && !line.starts_with("#[") {
            let name = line.split_once("fn ").and_then(|(_, l)| l.split_once('('));
            found.push(name.expect(line).0.to_string());
            marked = false;
        }
    }
    found
}

#[test]
fn every_test_that_needs_sandbox_exec_asks_the_gate_first() {
    let wrong: Vec<_> = GATED
        .iter()
        .filter(|(path, name)| !gated(&source(path), path, name))
        .collect();
    assert!(wrong.is_empty(), "no gate first: {wrong:#?}");
}

#[test]
fn a_test_added_where_the_sandbox_is_used_asks_the_gate_too() {
    let mut wrong = Vec::new();
    for (path, from) in SANDBOXED {
        let whole = source(path);
        let part = &whole[whole.find(from).expect(path)..];
        let names = tests_of(part);
        assert!(!names.is_empty(), "no test found in {path}");
        for name in names {
            if !UNGATED.contains(&name.as_str()) && !gated(&whole, path, &name) {
                wrong.push(format!("{path}: {name}"));
            }
        }
    }
    assert!(wrong.is_empty(), "no gate first: {wrong:#?}");
}

/// Set for the process that runs [`body_behind_the_gate`].
const BODY: &str = "KUREHA_TEST_GATE_BODY";
const RAN: &str = "the body behind the gate ran";

/// Not a test of its own: a gated body for the next test to run.
#[test]
fn body_behind_the_gate() {
    if std::env::var_os(BODY).is_none() {
        return;
    }
    if !common::sandbox_gate("body_behind_the_gate") {
        return;
    }
    let _ = writeln!(std::io::stderr(), "{RAN}");
}

/// This program again, for the gated body, with the refusal forced and `ci` as `CI`.
fn forced(ci: Option<&str>) -> Output {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", "body_behind_the_gate", "--nocapture"])
        .env(BODY, "1")
        .env(common::FORCE_SANDBOX_REFUSED, "1")
        .env_remove("CI");
    if let Some(ci) = ci {
        command.env("CI", ci);
    }
    // It runs one test that does nothing but ask the gate, and ends by itself.
    #[allow(clippy::disallowed_methods)]
    let out = command.output().unwrap();
    out
}

#[test]
fn a_forced_refusal_is_not_run_without_ci_and_a_failure_with_it() {
    for ci in [None, Some("1")] {
        let out = forced(ci);
        let said = [&out.stdout[..], &out.stderr[..]].concat();
        let said = String::from_utf8_lossy(&said);
        if !cfg!(target_os = "macos") {
            assert!(out.status.success() && said.contains(RAN), "{ci:?}: {said}");
            continue;
        }
        assert!(!said.contains(RAN), "{ci:?}: {said}");
        if ci.is_none() {
            let line = "NOT RUN body_behind_the_gate: forced by KUREHA_TEST_NO_SANDBOX=1";
            assert!(out.status.success() && said.contains(line), "{said}");
        } else {
            let line = "body_behind_the_gate cannot be left out in CI";
            assert!(!out.status.success() && said.contains(line), "{said}");
        }
    }
}
