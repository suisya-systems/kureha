//! kureha#374: a forget says where the text of a request can still be, also when the text was emptied
//! before and the request was never handed over. The expiry tells the person nothing, so this can be
//! the first time that they read it.
//!
//! The forget is the built program. No network; every text is made up.

use jiff::Timestamp;
use kureha::bot::expire;
use kureha::store;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

const WHERE: &str = "頼みごとの文は、次のところに残っていることがあります：";
const LONG_AGO: &str = "2020-01-01T00:00:00Z";
const LATER: &str = "2020-01-02T00:00:00Z";

/// A record in a folder of its own, with a request in each of `states` (state and why).
fn record(name: &str, states: &[(&str, &str)]) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("request-again-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("kureha.db");
    let conn = store::open(&path).unwrap();
    for (state, why) in states {
        conn.execute(
            "INSERT INTO request (account, receiver, key, text, taken_out, state, why, state_at, run,
                                  made_at, name, channel, message_id, form, drawn, told_at)
             VALUES (1, '机', lower(hex(randomblob(16))), '朝の一覧', 0, ?1, ?2, ?3, '', ?3, 'n', 1,
                     NULL, 'laid', '', NULL)",
            [state, why, LONG_AGO],
        )
        .unwrap();
    }
    path
}

fn kept(path: &Path) -> i64 {
    let conn = store::open(path).unwrap();
    let sql = "SELECT count(*) FROM request WHERE text <> ''";
    conn.query_row(sql, [], |r| r.get(0)).unwrap()
}

/// What `kureha forget --before <before>` says of requests: the lines that name them.
// It works on the record alone and ends by itself.
#[allow(clippy::disallowed_methods)]
fn forget(path: &Path, before: &str) -> Vec<String> {
    let out = Command::new(env!("CARGO_BIN_EXE_kureha"))
        .args(["forget", "--before", before])
        .env_clear()
        .env("HOME", path.parent().unwrap())
        .env("KUREHA_DB", path)
        .output()
        .unwrap();
    let said = String::from_utf8(out.stdout).unwrap();
    assert!(out.status.success(), "{said}");
    let lines = said.lines().filter(|l| l.contains("頼みごと"));
    lines.map(str::to_string).collect()
}

fn only_where(said: &[String]) {
    assert_eq!(said.len(), 1, "{said:#?}");
    assert!(said[0].starts_with(WHERE), "{said:#?}");
}

const NOT_HANDED: [(&str, &str); 3] = [("offered", ""), ("refused", ""), ("dismissed", "person")];

#[test]
fn a_forget_after_the_expiry_says_where_the_text_can_be() {
    let path = record("expiry", &NOT_HANDED);
    expire::spawn(path.clone(), 1);
    let watchdog = Instant::now() + Duration::from_secs(30);
    while kept(&path) > 0 {
        assert!(Instant::now() < watchdog, "watchdog: nothing expired");
        std::thread::sleep(Duration::from_millis(10));
    }
    only_where(&forget(&path, LATER));
}

#[test]
fn a_second_forget_says_it_again_and_only_of_requests_before_its_time() {
    let path = record("twice", &NOT_HANDED);
    let first = forget(&path, LATER);
    assert_eq!(first.len(), 2, "{first:#?}");
    only_where(&forget(&path, &Timestamp::now().to_string()));
    // Made at the very time that is given: not before it.
    assert_eq!(forget(&path, LONG_AGO), Vec::<String>::new());
}
