//! kureha#66: a leader that exits while a descendant of its group holds the output pipe does
//! not leave that descendant running, and the read does not wait for it.

use kureha::screen::read_command;
use std::os::unix::fs::PermissionsExt;
use std::time::{Duration, Instant};

fn ended(pid: i32) -> bool {
    match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Err(_) => true,
        Ok(s) => {
            let after = s.rsplit(')').next().unwrap_or("").trim_start();
            matches!(after.chars().next(), Some('Z') | Some('X'))
        }
    }
}

#[test]
fn a_descendant_left_by_an_exited_leader_is_killed_and_the_read_returns_at_once() {
    let dir = std::env::temp_dir().join(format!("kureha-screen-left-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let pidfile = dir.join("pid");
    let prog = dir.join("makiba");
    std::fs::write(
        &prog,
        format!(
            "#!/bin/sh\nsleep 600 &\necho $! > {}\necho '{{\"interface\": 2}}'\nexit 0\n",
            pidfile.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&prog, std::fs::Permissions::from_mode(0o755)).unwrap();

    let start = Instant::now();
    let result = read_command(prog.to_str().unwrap(), Duration::from_secs(20));
    assert!(start.elapsed() < Duration::from_secs(10), "the read waited");
    assert!(result.unwrap().contains("interface"));

    let pid: i32 = std::fs::read_to_string(&pidfile)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let wait = Instant::now();
    while !ended(pid) {
        assert!(wait.elapsed() < Duration::from_secs(10), "descendant left");
        std::thread::sleep(Duration::from_millis(20));
    }
}
