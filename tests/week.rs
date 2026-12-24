//! kureha#43: `kureha week` prints the week's numbers from the event log alone.

use jiff::Timestamp;
use kureha::store::{self, append, kind};
use kureha::week;
use std::path::PathBuf;
use std::process::Command;

fn t(s: &str) -> Timestamp {
    s.parse().unwrap()
}

/// A fixed log over the week 2026-01-01 .. 2026-01-08.
fn fixed_log(name: &str) -> PathBuf {
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}.db"));
    let _ = std::fs::remove_file(&path);
    let conn = store::open(&path).unwrap();
    let ev = |at: &str, k: &str, r: &str, d: &str| append(&conn, t(at), k, r, d).unwrap();
    let entry = |at: &str, id: &str, asked: &str| {
        let detail = format!("version v asked_at={asked}");
        ev(at, kind::OBSERVATION_RECORDED, id, &detail);
        ev(at, kind::NOTICE_QUEUED, &store::notice_ref(t(at)), "1 new");
    };
    let sent = |at: &str, queued: &str| {
        ev(at, kind::NOTICE_SENT, &store::notice_ref(t(queued)), "");
    };
    // Before the window: not counted.
    entry("2025-12-20T10:00:00Z", "answers:0", "2025-12-20T09:00:00Z");
    sent("2025-12-20T10:01:00Z", "2025-12-20T10:00:00Z");
    ev("2025-12-20T09:00:00Z", kind::STOP, "bot", "x");
    ev("2025-12-20T09:00:00Z", kind::START, "bot", "");
    // The first start ever (above) is outside the window; each start inside it is a restart.
    ev("2026-01-02T09:00:00Z", kind::START, "bot", "");
    // A: asked 120 s before it was told, gone 600 s after.
    entry("2026-01-02T10:01:00Z", "answers:1", "2026-01-02T10:00:00Z");
    sent("2026-01-02T10:02:00Z", "2026-01-02T10:01:00Z");
    ev("2026-01-02T10:12:00Z", kind::GONE, "answers:1", "version v");
    // B: asked 90 s, gone 300 s after told.
    entry("2026-01-02T11:00:00Z", "answers:2", "2026-01-02T10:59:00Z");
    sent("2026-01-02T11:00:30Z", "2026-01-02T11:00:00Z");
    ev("2026-01-02T11:05:30Z", kind::GONE, "answers:2", "version v");
    // C: asked 1200 s before it was told, and gone before that.
    entry("2026-01-02T12:00:00Z", "answers:3", "2026-01-02T11:50:00Z");
    ev("2026-01-02T12:05:00Z", kind::GONE, "answers:3", "version v");
    sent("2026-01-02T12:10:00Z", "2026-01-02T12:00:00Z");
    // D: gone and never told.
    entry("2026-01-03T12:00:00Z", "answers:4", "2026-01-03T11:00:00Z");
    ev("2026-01-03T12:01:00Z", kind::GONE, "answers:4", "version v");
    // Stops and restarts.
    ev("2026-01-04T08:00:00Z", kind::STOP, "bot", "x");
    ev("2026-01-04T08:00:10Z", kind::START, "bot", "");
    ev("2026-01-05T08:00:00Z", kind::STOP, "bot", "x");
    ev("2026-01-05T08:00:10Z", kind::START, "bot", "");
    // Unreadable 300 s, a repeat inside it, then unreadable to the end of the week (60 s).
    let source = |at: &str, k: &str| ev(at, k, "makiba", "");
    source("2026-01-06T13:00:00Z", kind::SOURCE_UNREADABLE);
    source("2026-01-06T13:02:00Z", kind::SOURCE_UNREADABLE);
    source("2026-01-06T13:05:00Z", kind::SOURCE_READABLE);
    source("2026-01-07T23:59:00Z", kind::SOURCE_UNREADABLE);
    path
}

const UNTIL: &str = "2026-01-08T00:00:00Z";

// `kureha week` only reads the DB and exits at once, so waiting for it with `output` is bounded.
#[allow(clippy::disallowed_methods)]
#[test]
fn numbers_from_a_fixed_event_log_match() {
    let path = fixed_log("week_fixed");
    let conn = store::open(&path).unwrap();
    let w = week::compute(&store::events(&conn, None).unwrap(), t(UNTIL));
    assert_eq!(w.from, t("2026-01-01T00:00:00Z"));
    assert_eq!(w.told, 3);
    assert_eq!(w.asked_to_told_median_s, Some(120));
    assert_eq!(w.asked_to_told_worst_s, Some(1200));
    assert_eq!(w.told_to_gone_median_s, Some(450));
    assert_eq!(w.gone_before_told, 2);
    assert_eq!(w.stops, 2);
    assert_eq!(w.restarts, 3);
    assert_eq!(w.unreadable_s, 360);

    // The command prints the same, as lines and as JSON, from the DB alone.
    let run = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_kureha"))
            .arg("week")
            .args(args)
            .args(["--until", UNTIL])
            .env("KUREHA_DB", &path)
            .env("KUREHA_MODEL", "[\"false\"]")
            .output()
            .unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{err}");
        String::from_utf8(out.stdout).unwrap()
    };
    let json: serde_json::Value = serde_json::from_str(&run(&["--json"])).unwrap();
    // The command adds keys of its own beside these (kureha#234); these stay as they are.
    for (key, value) in week::to_json(&w).as_object().unwrap() {
        assert_eq!(&json[key], value, "{key}");
    }
    assert_eq!(json["told"], 3);
    assert_eq!(json["asked_to_told_median_s"], 120);
    assert_eq!(json["asked_to_told_worst_s"], 1200);
    assert_eq!(json["told_to_gone_median_s"], 450);
    assert_eq!(json["gone_before_told"], 2);
    assert_eq!(json["stops"], 2);
    assert_eq!(json["restarts"], 3);
    assert_eq!(json["source_unreadable_s"], 360);
    let text = run(&[]);
    assert!(
        text.contains("お知らせした makiba の判断待ち\t3件\n"),
        "{text}"
    );
    assert!(
        text.contains("依頼からお知らせまで（最長）\t20分0秒\n"),
        "{text}"
    );
    assert!(
        text.contains("makiba を読めなかった時間\t6分0秒\n"),
        "{text}"
    );
}

#[test]
fn an_empty_log_has_no_times() {
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("week_empty.db");
    let _ = std::fs::remove_file(&path);
    let conn = store::open(&path).unwrap();
    let w = week::compute(&store::events(&conn, None).unwrap(), t(UNTIL));
    assert_eq!((w.told, w.stops, w.restarts, w.unreadable_s), (0, 0, 0, 0));
    assert_eq!(w.asked_to_told_median_s, None);
    assert_eq!(
        week::to_json(&w)["told_to_gone_median_s"],
        serde_json::Value::Null
    );
}

#[test]
fn an_outage_of_the_source_is_one_pair_of_events() {
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("week_outage.db");
    let _ = std::fs::remove_file(&path);
    let conn = store::open(&path).unwrap();
    let log = store::EventLog::open(&path).unwrap();
    for readable in [true, false, false, true, true, false] {
        log.source_read(readable);
    }
    let kinds: Vec<String> = store::events(&conn, None)
        .unwrap()
        .into_iter()
        .map(|e| e.kind)
        .collect();
    assert_eq!(
        kinds,
        ["source_unreadable", "source_readable", "source_unreadable"]
    );
}
