//! kureha#411, the edges of turning makiba off that its diff review found: DMs of other kinds queued
//! at the very time of one about new entries, and an entry that was already too late for `kureha
//! ready` when makiba was turned off and still waits when it is back.

use jiff::Timestamp;
use kureha::bot::readiness::{self, Targets};
use kureha::store::{self, Event, EventLog, kind};
use kureha::{makiba, screen};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

const CAPTURE: &str = include_str!("fixtures/screen_model_answers.json");
const OFF: &str = "makiba_off";
const BACK: &str = "makiba_back";

fn t(minute: i64) -> Timestamp {
    Timestamp::from_second(1_800_000_000 + minute * 60).unwrap()
}

fn fresh(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("off-edges-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("kureha.db")
}

fn turn_off(path: &Path) {
    let events = EventLog::open(path).unwrap();
    let nowhere = path.parent().unwrap().join("nothing-here");
    let (connected, _) =
        makiba::at_start(&events, Some(OsStr::new("off")), nowhere.as_os_str(), false).unwrap();
    assert!(!connected);
}

/// Queues a notice of `body` at `at` with the event of its kind; `<id>` in the reference or the detail
/// stands for the notice's id.
fn queue(conn: &Connection, at: Timestamp, event: (&str, &str, &str), body: &str) {
    conn.execute(
        "INSERT INTO notice (state, body, created_at) VALUES ('queued', ?1, ?2)",
        params![body, at.to_string()],
    )
    .unwrap();
    let id = conn.last_insert_rowid();
    let (kind, reference, detail) = event;
    let [reference, detail] = [reference, detail].map(|s| s.replace("<id>", &id.to_string()));
    store::append(conn, at, kind, &reference, &detail).unwrap();
}

#[test]
fn a_dm_of_another_kind_queued_at_the_same_time_stays() {
    let path = fresh("same-time");
    let conn = store::open(&path).unwrap();
    let dm = store::notice_ref(t(0));
    let others = [
        ("send_offered", "send@1", "notice=<id>"),
        ("send_control", "send@1", "notice=<id>"),
        ("send_told", "send@1", "outcome=sent notice=<id>"),
        ("check_told", "check@1", "state=in_use notice=<id>"),
        ("draft_told", "matter@1", "outcome=refused notice=<id>"),
        ("money_cap_told", "day@1#<id>", ""),
        ("no_model_told", "unset#<id>", ""),
        (kind::NOTICE_QUEUED, "partner-notice@1#<id>", ""),
    ];
    for event in others {
        queue(&conn, t(0), event, event.0);
    }
    // Both of a kureha older than `notice_entry`: they name no entry.
    let old = (
        kind::NOTICE_QUEUED,
        dm.as_str(),
        "1 new observation(s), to channel 1",
    );
    queue(&conn, t(0), old, "new entries");
    queue(
        &conn,
        t(0),
        (kind::NOTICE_QUEUED, &dm, "entries gone"),
        "gone",
    );

    turn_off(&path);
    let mut left = conn
        .prepare("SELECT body FROM notice WHERE state = 'queued' ORDER BY id")
        .unwrap();
    let left: Vec<String> = left
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(left, others.map(|(kind, _, _)| kind));
}

/// What `kureha ready` counts as lost and as waiting at `until`.
fn judged(events: &[Event], until: Timestamp) -> (usize, usize) {
    let targets = Targets::default();
    let n = readiness::count(events, until);
    (n.lost_by(&targets), n.waiting_by(&targets))
}

#[test]
fn an_entry_too_late_before_the_time_off_stays_lost_until_it_is_told() {
    let event = |minute: i64, kind: &str, reference: &str| Event {
        id: 0,
        at: t(minute),
        kind: kind.to_string(),
        reference: reference.to_string(),
        detail: String::new(),
    };
    let one = "answers:1";
    let around = |off: i64| {
        vec![
            event(0, kind::OBSERVATION_RECORDED, one),
            event(off, OFF, "bot"),
            event(30, kind::OBSERVATION_RECORDED, one),
            event(30, BACK, "bot"),
        ]
    };
    // Ten minutes untold before it, and told as new at the return, but not sent yet.
    let late = around(10);
    assert_eq!(judged(&late, t(30)), (1, 0));
    // One minute before it: the next minutes add to that one.
    let young = around(1);
    assert_eq!(judged(&young, t(30)), (0, 1));
    assert_eq!(judged(&young, t(31)), (0, 1));
    assert_eq!(judged(&young, t(32)), (1, 0));
    // Turned off once more: what it waited before both counts, and going meanwhile keeps it.
    let twice = [
        around(10),
        vec![
            event(31, OFF, "bot"),
            event(40, kind::GONE, one),
            event(40, BACK, "bot"),
        ],
    ]
    .concat();
    assert_eq!(judged(&twice, t(60)), (1, 0));
    // Its DM arrives.
    let dm = store::notice_ref(t(30));
    let told = [late, vec![event(35, kind::NOTICE_SENT, &dm)]].concat();
    assert_eq!(judged(&told, t(60)), (0, 0));
}

#[test]
fn an_entry_does_not_age_by_parts_of_a_second_while_it_is_off() {
    let event = |ms: i64, kind: &str, reference: &str| Event {
        id: 0,
        at: t(0) + jiff::SignedDuration::from_millis(ms),
        kind: kind.to_string(),
        reference: reference.to_string(),
        detail: String::new(),
    };
    // 120.5 seconds old at the start with `off`, which is not past 120, and 0.6 seconds of it.
    let events = [
        event(0, kind::OBSERVATION_RECORDED, "answers:1"),
        event(120_500, OFF, "bot"),
    ];
    let until = t(0) + jiff::SignedDuration::from_millis(121_100);
    assert_eq!(judged(&events, until), (0, 1));
}

#[test]
fn the_record_of_a_late_entry_that_comes_back_says_the_same() {
    let path = fresh("record");
    let mut conn = store::open(&path).unwrap();
    let capture: Value = serde_json::from_str(CAPTURE).unwrap();
    let model = json!({
        "answers": {"entries": [capture["model"]["answers"]["entries"][0]]},
        "merges": [], "hand_merges": []
    });
    let entries = screen::parse(&json!({"interface": 3, "model": model}).to_string()).unwrap();
    let now = Timestamp::now();
    let ago = |minutes: i64| now - jiff::SignedDuration::from_mins(minutes);
    let read = |conn: &mut Connection, at: Timestamp| {
        store::record_and_queue(conn, &entries, at, true, |_| String::new(), |_| "dm".into())
            .unwrap()
    };
    read(&mut conn, ago(20));
    turn_off(&path);
    // The first read after it, whose DM is still queued.
    let (added, _) = read(&mut conn, Timestamp::now());
    assert_eq!(added, 1);
    let events = store::events(&conn, None).unwrap();
    assert_eq!(events.iter().filter(|e| e.kind == BACK).count(), 1);
    assert_eq!(judged(&events, Timestamp::now()), (1, 0));
}
