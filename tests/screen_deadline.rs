//! kureha#66: `makiba screen model` runs under a deadline that kills and reaps its process
//! group; a read that hit the deadline is a failed read, and a late answer is never used.

mod common;

use kureha::Error;
use kureha::screen::read_command;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("kureha-screen-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn stand_in(dir: &Path, body: &str) -> PathBuf {
    let p = dir.join("makiba");
    std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    p
}

/// Whether `pid` is gone or only a zombie.
fn ended(pid: i32) -> bool {
    common::process_ended(pid)
}

#[test]
fn a_hung_makiba_is_killed_with_its_group_at_the_deadline_and_the_caller_gets_an_error() {
    let dir = scratch("hang");
    let pidfile = dir.join("pid");
    // A leader that waits, and a descendant in its group that holds the output pipe.
    let prog = stand_in(
        &dir,
        &format!("sleep 600 &\necho $! > {}\nwait", pidfile.display()),
    );

    // The deadline may pass before a new script got as far as naming its descendant (a slow
    // start): then there is no kill of a descendant to see, and a longer one is tried.
    for deadline in [500, 2000, 8000] {
        let start = Instant::now();
        let result = read_command(prog.to_str().unwrap(), Duration::from_millis(deadline));
        let took = start.elapsed();

        match result {
            Err(Error::Command(text)) => assert!(text.contains("deadline"), "{text}"),
            other => panic!("expected a deadline error, got {other:?}"),
        }
        assert!(took < Duration::from_secs(10), "returned after {took:?}");
        if std::fs::read_to_string(&pidfile).is_ok_and(|t| t.ends_with('\n')) {
            break;
        }
    }

    let pid: i32 = std::fs::read_to_string(&pidfile)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let wait = Instant::now();
    while !ended(pid) {
        assert!(
            wait.elapsed() < Duration::from_secs(10),
            "the descendant outlived the group kill"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn an_answer_that_comes_after_the_deadline_is_not_used() {
    let dir = scratch("late");
    let prog = stand_in(&dir, "sleep 2\necho '{\"interface\": 3, \"model\": {}}'");
    let result = read_command(prog.to_str().unwrap(), Duration::from_millis(300));
    assert!(matches!(result, Err(Error::Command(_))), "{result:?}");
}

#[test]
fn a_prompt_answer_is_returned() {
    let dir = scratch("ok");
    let prog = stand_in(&dir, "echo '{\"interface\": 3, \"model\": {}}'");
    let text = read_command(prog.to_str().unwrap(), Duration::from_secs(10)).unwrap();
    assert!(text.contains("\"interface\""));
}

#[test]
fn a_failing_makiba_keeps_its_stderr_as_the_error() {
    let dir = scratch("fail");
    let prog = stand_in(&dir, "echo boom >&2\nexit 3");
    match read_command(prog.to_str().unwrap(), Duration::from_secs(10)) {
        Err(Error::Command(text)) => assert_eq!(text, "boom"),
        other => panic!("{other:?}"),
    }
}
