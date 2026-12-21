//! kureha#139: for new mail the program asks the model whether a thread needs a reply from the
//! person and, if so, writes a "needs reply" matter naming the row.
//!
//! What is handed is the program's choice (per message only its place, whether the person wrote
//! it, its date and its text after the header block), each handed row is recorded in `handover`,
//! an expired or forgotten row is never handed, the calls go through the money caps, a thread has
//! at most one open matter, and the row, thread and summary come from the record, never from the
//! model's words. The morning list names the open matters. Nothing is sent.

use jiff::civil::Time;
use jiff::tz::{self, TimeZone};
use jiff::{SignedDuration, Timestamp};
use kureha::Error;
use kureha::bot::awaited;
use kureha::bot::money::{Price, Priced};
use kureha::bot::needs_reply::{self, Report, Settings};
use kureha::bot::{Bot, Children, Clock, Config, Discord, InteractionRef, Log, Model, ModelError};
use kureha::bot::{Outgoing, Source};
use kureha::store::EventLog;
use rusqlite::{Connection, params};
use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const ME: &str = "me@example.com";
const BOB: &str = "bob@example.com";

fn now() -> Timestamp {
    "2026-12-20T09:00:00Z".parse().unwrap()
}

fn db_path(name: &str) -> PathBuf {
    let d = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("needs-reply-{name}"));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d.join("kureha.db")
}

fn log(name: &str) -> EventLog {
    EventLog::open(&db_path(name)).unwrap()
}

fn settings() -> Settings {
    Settings {
        self_addrs: vec![ME.to_string()],
        model: Some("m1".to_string()),
    }
}

fn block_on<F: Future>(f: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(f)
}

/// One mail row as the connector writes it: the raw message as the body, its headers in `detail`.
/// `from` `None` leaves the key out of `detail`.
fn put(
    c: &Connection,
    source_ref: &str,
    thread: &str,
    from: Option<&str>,
    date: &str,
    subject: &str,
    text: &str,
) -> i64 {
    let mut detail = serde_json::json!({ "thread": thread, "date": date, "subject": subject });
    if let Some(from) = from {
        detail["from"] = serde_json::Value::String(from.to_string());
    }
    let body = format!(
        "From: {}\nTo: {ME}\nSubject: {subject}\nMessage-ID: <{source_ref}@example.com>\n\n{text}",
        from.unwrap_or("someone")
    );
    c.execute(
        "INSERT INTO source_observation
             (account, source, source_ref, version, body, detail, observed_at)
         VALUES (1, 'mail', ?1, ?2, ?3, ?4, ?5)",
        params![
            source_ref,
            format!("v-{source_ref}"),
            body,
            detail.to_string(),
            date
        ],
    )
    .unwrap();
    c.last_insert_rowid()
}

/// Forget wrote its `deleted` row for this row (#96 keeps it; the row is still here, as in a
/// forget in flight).
fn forget(c: &Connection, id: i64, source_ref: &str) {
    c.execute(
        "INSERT INTO deleted (account, at, source_table, source_id, source, source_ref, version)
         VALUES (1, '2026-12-20T00:00:00Z', 'source_observation', ?1, 'mail', ?2, ?3)",
        params![id, source_ref, format!("v-{source_ref}")],
    )
    .unwrap();
}

fn answering(
    answer: &'static str,
    prompts: &Arc<Mutex<Vec<String>>>,
) -> impl FnMut(String) -> std::future::Ready<Result<String, ModelError>> {
    let prompts = prompts.clone();
    move |p| {
        prompts.lock().unwrap().push(p);
        std::future::ready(Ok(answer.to_string()))
    }
}

fn pass(log: &EventLog, answer: &'static str) -> (Report, Vec<String>) {
    let prompts = Arc::new(Mutex::new(Vec::new()));
    let report = block_on(needs_reply::judge_new_mail(
        log,
        &settings(),
        now(),
        answering(answer, &prompts),
    ))
    .unwrap();
    let asked = prompts.lock().unwrap().clone();
    (report, asked)
}

/// (id, kind, source row, state, written_by, summary) of every matter.
type MatterRow = (i64, String, i64, String, String, String);

fn matters(log: &EventLog) -> Vec<MatterRow> {
    log.with_conn(|c| {
        let mut s = c
            .prepare(
                "SELECT id, kind, source_observation_id, state, written_by, summary
                 FROM matter ORDER BY id",
            )
            .unwrap();
        s.query_map([], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
            ))
        })
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap()
    })
}

/// The `handover` rows: (provider, model, source_table, source_id).
fn handovers(log: &EventLog) -> Vec<(String, Option<String>, String, i64)> {
    log.with_conn(|c| {
        let mut s = c
            .prepare("SELECT provider, model, source_table, source_id FROM handover ORDER BY id")
            .unwrap();
        s.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
    })
}

fn handed_ids(log: &EventLog) -> BTreeSet<i64> {
    handovers(log).into_iter().map(|h| h.3).collect()
}

/// (ref, detail) of every event of `kind`.
fn events(log: &EventLog, kind: &str) -> Vec<(String, String)> {
    log.with_conn(|c| {
        let mut s = c
            .prepare("SELECT \"ref\", detail FROM event WHERE kind = ?1 ORDER BY id")
            .unwrap();
        s.query_map([kind], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
    })
}

/// The messages of a prompt, as handed: the JSON array after its last line of instructions.
fn handed_messages(prompt: &str) -> Vec<serde_json::Value> {
    let start = prompt.rfind("\n[").expect("the thread is a JSON array") + 1;
    serde_json::from_str::<Vec<serde_json::Value>>(prompt[start..].trim()).unwrap()
}

#[test]
fn yes_writes_one_matter_naming_the_newest_row_from_the_record() {
    let log = log("yes");
    let (mine, bobs) = log.with_conn(|c| {
        let mine = put(
            c,
            "ref-a",
            "t1",
            Some(ME),
            "2026-12-18T09:00:00Z",
            "Lunch",
            "Hi Bob, lunch?",
        );
        let bobs = put(
            c,
            "ref-b",
            "t1",
            Some(BOB),
            "2026-12-19T09:00:00Z",
            "Re: Lunch",
            "Sure, which day?\n-- \nBob, sig.bob@example.org",
        );
        (mine, bobs)
    });
    let (report, prompts) = pass(&log, r#"{"needs_reply": true}"#);
    assert_eq!(report.asked, 1);
    assert_eq!(report.matters, 1);
    let m = matters(&log);
    assert_eq!(m.len(), 1);
    let (_, kind, row, state, by, summary) = &m[0];
    assert_eq!(
        (
            kind.as_str(),
            *row,
            state.as_str(),
            by.as_str(),
            summary.as_str()
        ),
        ("needs_reply", bobs, "open", "ai", "Re: Lunch")
    );
    // Each handed row is recorded, as kureha#100 records it.
    let h = handovers(&log);
    assert_eq!(h.len(), 2);
    for (provider, model, table, _) in &h {
        assert_eq!(provider, "model-command");
        assert_eq!(model.as_deref(), Some("m1"));
        assert_eq!(table, "source_observation");
    }
    assert_eq!(handed_ids(&log), BTreeSet::from([mine, bobs]));
    // Exactly these fields per message, oldest first; the judged row is the last one.
    let prompt = &prompts[0];
    let handed = handed_messages(prompt);
    assert_eq!(
        handed,
        vec![
            serde_json::json!({"n": 1, "from_person": true, "date": "2026-12-18T09:00:00Z",
                               "text": "Hi Bob, lunch?"}),
            serde_json::json!({"n": 2, "from_person": false, "date": "2026-12-19T09:00:00Z",
                               "text": "Sure, which day?\n-- \nBob, sig.bob@example.org"}),
        ]
    );
    // No header field, no source_ref: the body's own text (a signature address) is handed as it is.
    for absent in [
        "From:",
        "To:",
        "Subject:",
        "Message-ID",
        BOB,
        ME,
        "ref-a",
        "ref-b",
        "Lunch",
    ] {
        assert!(!prompt.contains(absent), "{absent} was handed: {prompt}");
    }
    assert!(prompt.contains("sig.bob@example.org"));
    let judged = events(&log, needs_reply::JUDGED);
    assert_eq!(judged.len(), 1);
    assert_eq!(judged[0].0, format!("mail-row@{bobs}"));
    assert!(judged[0].1.contains("outcome=yes"), "{:?}", judged[0]);
}

#[test]
fn on_an_equal_date_the_other_partys_message_is_the_newest() {
    let log = log("tie");
    let bobs = log.with_conn(|c| {
        let bobs = put(
            c,
            "ref-b",
            "t1",
            Some(BOB),
            "2026-12-19T09:00:00Z",
            "Q",
            "Bob asks",
        );
        put(
            c,
            "ref-a",
            "t1",
            Some(ME),
            "2026-12-19T09:00:00Z",
            "Q",
            "I write too",
        );
        bobs
    });
    let (report, prompts) = pass(&log, r#"{"needs_reply": true}"#);
    assert_eq!(report.matters, 1);
    assert_eq!(matters(&log)[0].2, bobs);
    let handed = handed_messages(&prompts[0]);
    assert_eq!(handed.last().unwrap()["text"], "Bob asks");
}

#[test]
fn a_message_without_a_sender_takes_no_part() {
    let log = log("no-from");
    let bobs = log.with_conn(|c| {
        let bobs = put(
            c,
            "ref-b",
            "t1",
            Some(BOB),
            "2026-12-19T09:00:00Z",
            "Q",
            "Bob asks",
        );
        put(
            c,
            "ref-x",
            "t1",
            None,
            "2026-12-19T12:00:00Z",
            "Q",
            "NO-SENDER-TEXT",
        );
        bobs
    });
    let (report, prompts) = pass(&log, r#"{"needs_reply": true}"#);
    assert_eq!(report.matters, 1);
    assert_eq!(matters(&log)[0].2, bobs);
    assert_eq!(handed_ids(&log), BTreeSet::from([bobs]));
    assert!(!prompts[0].contains("NO-SENDER-TEXT"));
    assert_eq!(
        handed_messages(&prompts[0]).last().unwrap()["text"],
        "Bob asks"
    );
}

#[test]
fn an_answer_with_another_field_or_not_an_object_is_refused() {
    for (n, answer) in [
        r#"{"needs_reply": true, "row": 1}"#,
        r#"{"needs_reply": true, "to": "x@example.com"}"#,
        r#"[true]"#,
        "Yes, Bob needs an answer.",
        r#"{}"#,
    ]
    .into_iter()
    .enumerate()
    {
        let log = log(&format!("refused-{n}"));
        let bobs = log.with_conn(|c| {
            put(
                c,
                "ref-b",
                "t1",
                Some(BOB),
                "2026-12-19T09:00:00Z",
                "Q",
                "Bob asks",
            )
        });
        let (report, _) = pass(&log, answer);
        assert_eq!(report.asked, 1, "{answer}");
        assert!(matters(&log).is_empty(), "{answer}");
        let judged = events(&log, needs_reply::JUDGED);
        assert_eq!(judged.len(), 1, "{answer}");
        assert_eq!(judged[0].0, format!("mail-row@{bobs}"));
        assert!(judged[0].1.contains("outcome=unreadable"), "{answer}");
        // That row is not asked again.
        let (again, _) = pass(&log, r#"{"needs_reply": true}"#);
        assert_eq!(again.asked, 0, "{answer}");
        assert!(matters(&log).is_empty(), "{answer}");
    }
}

#[test]
fn no_writes_no_matter_and_a_newer_message_is_asked_again() {
    let log = log("no");
    log.with_conn(|c| {
        put(
            c,
            "ref-b",
            "t1",
            Some(BOB),
            "2026-12-18T09:00:00Z",
            "Q",
            "FYI",
        )
    });
    let (report, _) = pass(&log, r#"{"needs_reply": false}"#);
    assert_eq!((report.asked, report.matters), (1, 0));
    assert!(matters(&log).is_empty());
    assert!(
        events(&log, needs_reply::JUDGED)[0]
            .1
            .contains("outcome=no")
    );
    let (again, _) = pass(&log, r#"{"needs_reply": true}"#);
    assert_eq!(again.asked, 0);
    let newer = log.with_conn(|c| {
        put(
            c,
            "ref-c",
            "t1",
            Some(BOB),
            "2026-12-19T09:00:00Z",
            "Q",
            "Can you answer?",
        )
    });
    let (third, prompts) = pass(&log, r#"{"needs_reply": true}"#);
    assert_eq!((third.asked, third.matters), (1, 1));
    assert_eq!(matters(&log)[0].2, newer);
    assert_eq!(handed_messages(&prompts[0]).len(), 2);
}

#[test]
fn expired_and_forgotten_rows_are_never_handed() {
    let log = log("expired");
    let (old, gone, newest) = log.with_conn(|c| {
        let old = put(
            c,
            "ref-o",
            "t1",
            Some(BOB),
            "2026-11-01T09:00:00Z",
            "Q",
            "OLD-TEXT",
        );
        let gone = put(
            c,
            "ref-g",
            "t1",
            Some(BOB),
            "2026-12-10T09:00:00Z",
            "Q",
            "FORGOTTEN-TEXT",
        );
        forget(c, gone, "ref-g");
        let newest = put(
            c,
            "ref-n",
            "t1",
            Some(BOB),
            "2026-12-19T09:00:00Z",
            "Q",
            "NEWEST-TEXT",
        );
        // The expiry pass empties the old body just before the pass.
        assert_eq!(
            kureha::bot::expire::expire_bodies(c, 1, now(), 30).unwrap(),
            1
        );
        (old, gone, newest)
    });
    let (report, prompts) = pass(&log, r#"{"needs_reply": true}"#);
    assert_eq!(report.matters, 1);
    let handed = handed_ids(&log);
    assert_eq!(handed, BTreeSet::from([newest]));
    assert!(!handed.contains(&old) && !handed.contains(&gone));
    let messages = handed_messages(&prompts[0]);
    assert_eq!(messages.len(), 1);
    assert!(!prompts[0].contains("FORGOTTEN-TEXT"));
    assert!(!prompts[0].contains("OLD-TEXT"));

    // A thread whose newest row has expired, or was forgotten, is not asked at all.
    let log = self::log("expired-newest");
    log.with_conn(|c| {
        put(
            c,
            "ref-e",
            "t1",
            Some(BOB),
            "2026-12-19T09:00:00Z",
            "Q",
            "E",
        );
        c.execute(
            "UPDATE source_observation SET body = '', body_expired_at = '2026-12-20T00:00:00Z'",
            [],
        )
        .unwrap();
        let f = put(
            c,
            "ref-f",
            "t2",
            Some(BOB),
            "2026-12-19T09:00:00Z",
            "Q",
            "F",
        );
        forget(c, f, "ref-f");
    });
    let (report, prompts) = pass(&log, r#"{"needs_reply": true}"#);
    assert_eq!(report.asked, 0);
    assert!(prompts.is_empty());
    assert!(handovers(&log).is_empty());
    assert!(matters(&log).is_empty());
}

#[test]
fn a_thread_has_at_most_one_open_matter() {
    let log = log("one-open");
    log.with_conn(|c| {
        put(
            c,
            "ref-b",
            "t1",
            Some(BOB),
            "2026-12-18T09:00:00Z",
            "Q",
            "One",
        )
    });
    let (first, _) = pass(&log, r#"{"needs_reply": true}"#);
    assert_eq!(first.matters, 1);
    let (second, _) = pass(&log, r#"{"needs_reply": true}"#);
    assert_eq!(second.asked, 0);
    // A new message of the other party in the thread with an open matter is not asked.
    log.with_conn(|c| {
        put(
            c,
            "ref-c",
            "t1",
            Some(BOB),
            "2026-12-19T09:00:00Z",
            "Q",
            "Two",
        )
    });
    let (third, prompts) = pass(&log, r#"{"needs_reply": true}"#);
    assert_eq!(third.asked, 0);
    assert!(prompts.is_empty());
    assert_eq!(matters(&log).len(), 1);
}

#[test]
fn the_persons_reply_closes_the_matter() {
    let log = log("closed");
    log.with_conn(|c| {
        put(
            c,
            "ref-b",
            "t1",
            Some(BOB),
            "2026-12-18T09:00:00Z",
            "Q",
            "Question",
        )
    });
    pass(&log, r#"{"needs_reply": true}"#);
    let id = matters(&log)[0].0;
    log.with_conn(|c| {
        put(
            c,
            "ref-a",
            "t1",
            Some(ME),
            "2026-12-19T09:00:00Z",
            "Re: Q",
            "Answer",
        )
    });
    let (report, prompts) = pass(&log, r#"{"needs_reply": true}"#);
    assert_eq!((report.closed, report.asked), (1, 0));
    assert!(prompts.is_empty());
    assert_eq!(matters(&log)[0].3, "done");
    assert_eq!(
        events(&log, needs_reply::CLOSED)
            .into_iter()
            .map(|e| e.0)
            .collect::<Vec<_>>(),
        vec![format!("matter@{id}")]
    );
    let open = log.with_conn(|c| needs_reply::open_matters(c, 1)).unwrap();
    assert!(open.is_empty());
}

#[test]
fn person_wrote_last_old_thread_or_no_self_address_is_not_asked() {
    let log = log("not-asked");
    log.with_conn(|c| {
        put(
            c,
            "ref-1",
            "t1",
            Some(BOB),
            "2026-12-18T09:00:00Z",
            "Q",
            "Bob",
        );
        put(
            c,
            "ref-2",
            "t1",
            Some(ME),
            "2026-12-19T09:00:00Z",
            "Q",
            "Me",
        );
        // Eight days old: past RECENT_DAYS.
        put(
            c,
            "ref-3",
            "t2",
            Some(BOB),
            "2026-12-12T08:00:00Z",
            "Q",
            "Old",
        );
    });
    let (report, prompts) = pass(&log, r#"{"needs_reply": true}"#);
    assert_eq!(report.asked, 0);
    assert!(prompts.is_empty());

    let log2 = self::log("no-self");
    log2.with_conn(|c| {
        put(
            c,
            "ref-1",
            "t1",
            Some(BOB),
            "2026-12-19T09:00:00Z",
            "Q",
            "Bob",
        )
    });
    let prompts = Arc::new(Mutex::new(Vec::new()));
    let none = Settings {
        self_addrs: Vec::new(),
        model: None,
    };
    let report = block_on(needs_reply::judge_new_mail(
        &log2,
        &none,
        now(),
        answering(r#"{"needs_reply": true}"#, &prompts),
    ))
    .unwrap();
    assert_eq!(report.asked, 0);
    assert!(prompts.lock().unwrap().is_empty());
    assert!(matters(&log2).is_empty());
}

/// A model that answers yes and counts its calls.
struct Yes(Arc<Mutex<usize>>);

impl Model for Yes {
    async fn ask(&self, _: &Arc<Children>, _: String) -> Result<String, ModelError> {
        *self.0.lock().unwrap() += 1;
        Ok(r#"{"needs_reply": true}"#.to_string())
    }
}

fn priced(path: &Path, calls: &Arc<Mutex<usize>>, day_cap: i64) -> Priced<Yes> {
    let settings = kureha::bot::money::Settings {
        model: Some("m1".to_string()),
        prices: BTreeMap::from([(
            "m1".to_string(),
            Price {
                currency: "USD".to_string(),
                per_call_micros: 20_000,
            },
        )]),
        currency: Some("USD".to_string()),
        day_cap_micros: Some(day_cap),
        month_cap_micros: Some(10_000_000),
        zone: TimeZone::UTC,
    };
    Priced::new(Yes(calls.clone()), path, settings).unwrap()
}

#[test]
fn calls_stay_inside_the_money_caps() {
    let path = db_path("money");
    let log = EventLog::open(&path).unwrap();
    log.with_conn(|c| {
        put(
            c,
            "ref-b",
            "t1",
            Some(BOB),
            "2026-12-19T09:00:00Z",
            "Q",
            "Bob",
        )
    });
    let calls = Arc::new(Mutex::new(0));
    let children = Arc::new(Children::new());
    // A day's cap below the price of one call: the model is not asked.
    let model = priced(&path, &calls, 10_000);
    let report = block_on(needs_reply::judge_new_mail(&log, &settings(), now(), |p| {
        model.ask_within(&children, p, needs_reply::LIMIT)
    }))
    .unwrap();
    assert_eq!(*calls.lock().unwrap(), 0);
    assert_eq!(report.matters, 0);
    assert!(matters(&log).is_empty());
    assert!(!events(&log, "money_call_refused").is_empty());
    assert_eq!(events(&log, needs_reply::FAILED).len(), 1);
    assert!(events(&log, needs_reply::JUDGED).is_empty());
    // With room under the caps the next pass asks, and the cost is in `spend`.
    let model = priced(&path, &calls, 1_000_000);
    let report = block_on(needs_reply::judge_new_mail(&log, &settings(), now(), |p| {
        model.ask_within(&children, p, needs_reply::LIMIT)
    }))
    .unwrap();
    assert_eq!(*calls.lock().unwrap(), 1);
    assert_eq!(report.matters, 1);
    let spent: i64 = log
        .with_conn(|c| c.query_row("SELECT COUNT(*) FROM spend", [], |r| r.get(0)))
        .unwrap();
    assert_eq!(spent, 1);
}

#[test]
fn at_most_five_threads_a_pass_and_a_failing_thread_does_not_starve_others() {
    let log = log("per-pass");
    log.with_conn(|c| {
        for n in 1..=7 {
            put(
                c,
                &format!("ref-{n}"),
                &format!("t{n}"),
                Some(BOB),
                &format!("2026-12-19T0{n}:00:00Z"),
                "Q",
                &format!("TEXT-{n}"),
            );
        }
    });
    let text = |p: &String| handed_messages(p).last().unwrap()["text"].clone();
    // A failing model: the pass ends at its first call, the newest thread.
    let tried = Arc::new(Mutex::new(Vec::new()));
    let seen = tried.clone();
    let report = block_on(needs_reply::judge_new_mail(
        &log,
        &settings(),
        now(),
        move |p| {
            seen.lock().unwrap().push(p);
            std::future::ready(Err(ModelError::Failed("down".into())))
        },
    ))
    .unwrap();
    assert_eq!(report.asked, 1);
    let tried: Vec<_> = tried.lock().unwrap().iter().map(text).collect();
    assert_eq!(tried, vec!["TEXT-7"]);
    assert_eq!(events(&log, needs_reply::FAILED).len(), 1);
    // The next pass asks five, the threads never tried first, newest first.
    let (second, prompts) = pass(&log, r#"{"needs_reply": false}"#);
    assert_eq!(second.asked, needs_reply::PER_PASS);
    let asked: Vec<_> = prompts.iter().map(text).collect();
    assert_eq!(
        asked,
        vec!["TEXT-6", "TEXT-5", "TEXT-4", "TEXT-3", "TEXT-2"]
    );
    // Then the last one never tried, and the one that failed after it.
    let (third, prompts) = pass(&log, r#"{"needs_reply": false}"#);
    assert_eq!(third.asked, 2);
    let asked: Vec<_> = prompts.iter().map(text).collect();
    assert_eq!(asked, vec!["TEXT-1", "TEXT-7"]);
}

#[test]
fn a_message_read_in_during_the_call_leaves_no_stale_matter() {
    for (n, (from, text)) in [(ME, "the person's reply"), (BOB, "one more from Bob")]
        .into_iter()
        .enumerate()
    {
        let log = log(&format!("during-{n}"));
        log.with_conn(|c| {
            put(
                c,
                "ref-b",
                "t1",
                Some(BOB),
                "2026-12-18T09:00:00Z",
                "Q",
                "Q?",
            )
        });
        // The mail is read in while the model is answering.
        let report = block_on(needs_reply::judge_new_mail(
            &log,
            &settings(),
            now(),
            |_| {
                log.with_conn(|c| {
                    put(
                        c,
                        "ref-c",
                        "t1",
                        Some(from),
                        "2026-12-19T09:00:00Z",
                        "Q",
                        text,
                    )
                });
                std::future::ready(Ok(r#"{"needs_reply": true}"#.to_string()))
            },
        ))
        .unwrap();
        assert_eq!((report.asked, report.matters), (1, 0), "{from}");
        assert!(matters(&log).is_empty(), "{from}");
        assert!(events(&log, needs_reply::JUDGED).is_empty(), "{from}");
        // The next pass judges the thread's new newest row (none when the person wrote last).
        let (next, prompts) = pass(&log, r#"{"needs_reply": true}"#);
        if from == BOB {
            assert_eq!(next.matters, 1);
            assert_eq!(handed_messages(&prompts[0]).last().unwrap()["text"], text);
        } else {
            assert_eq!(next.asked, 0);
        }
    }
}

// The bot: the mail loop writes the matter, and the morning list names it.

const PERSON: u64 = 1;
const DM: u64 = 1000 + PERSON;

struct StandIn {
    sent: Mutex<Vec<(u64, Outgoing)>>,
}

impl StandIn {
    fn dms(&self) -> Vec<String> {
        self.sent
            .lock()
            .unwrap()
            .iter()
            .filter(|(c, _)| *c == DM)
            .map(|(_, m)| m.text.clone())
            .collect()
    }
}

impl Discord for StandIn {
    async fn send(&self, channel: u64, msg: Outgoing) -> Result<(), String> {
        self.sent.lock().unwrap().push((channel, msg));
        Ok(())
    }
    async fn open_dm(&self, user: u64) -> Result<u64, String> {
        Ok(1000 + user)
    }
    async fn respond(&self, _: &InteractionRef, _: Outgoing) -> Result<(), String> {
        Ok(())
    }
    async fn defer(&self, _: &InteractionRef) -> Result<(), String> {
        Ok(())
    }
    async fn followup(&self, _: &InteractionRef, _: Outgoing) -> Result<(), String> {
        Ok(())
    }
}

struct Quiet;
impl Log for Quiet {
    fn line(&self, _: &str) {}
}

/// Wall time that moves with tokio's (paused) time, from `base`.
struct TestClock {
    base: Timestamp,
    start: tokio::time::Instant,
}

impl Clock for TestClock {
    fn now(&self) -> Timestamp {
        let elapsed = SignedDuration::try_from(self.start.elapsed()).unwrap();
        self.base.checked_add(elapsed).unwrap()
    }
}

/// makiba's screen: one answer entry, none, or unreadable.
enum Screen {
    One,
    Empty,
    Down,
}

impl Source for Screen {
    fn read(&self) -> Result<String, Error> {
        let entries = match self {
            Screen::One => {
                r#"{"id": 7, "version": "v7", "task_id": "r1", "project": "p", "age_s": 60, "recommended_answer": "yes"}"#
            }
            Screen::Empty => "",
            Screen::Down => return Err(Error::Command("makiba is down".into())),
        };
        Ok(format!(
            r#"{{"interface": 3, "model": {{"answers": {{"entries": [{entries}]}}}}}}"#
        ))
    }
}

const HEAD: &str =
    "返信が必要なメール 1件（相手が最後に書き、モデルが返信が要ると判断したスレッド）";
const LINE: &str = "・Lunch next week (bob@example.com) — 12月18日に受信";

fn maildir(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("needs-reply-mail-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("cur")).unwrap();
    std::fs::create_dir_all(dir.join("new")).unwrap();
    std::fs::write(
        dir.join("cur").join("1.bob:2,S"),
        "From: Bob <bob@example.com>\r\nTo: me@example.com\r\nSubject: Re: Lunch next week\r\n\
         Date: Fri, 18 Dec 2026 10:00:00 +0900\r\nMessage-ID: <b1@example.com>\r\n\
         References: <a1@example.com>\r\n\r\nCan you do Tuesday?\r\n",
    )
    .unwrap();
    dir
}

/// Runs the bot's mail loop and morning loop with `screen` until the morning list of 09:00
/// (UTC+9) on 2026-12-19 is sent, and returns it with the record.
fn morning_with(name: &str, screen: Screen) -> (String, Arc<EventLog>) {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build()
        .unwrap();
    rt.block_on(async move {
        let events = Arc::new(EventLog::open(&db_path(name)).unwrap());
        let discord = Arc::new(StandIn {
            sent: Mutex::new(Vec::new()),
        });
        let config = Config {
            person: PERSON,
            defer_after: Duration::from_secs(3),
            stop_limit: Duration::from_secs(5),
        };
        let calls = Arc::new(Mutex::new(0));
        let bot = Bot::with_events(
            config,
            discord.clone(),
            Yes(calls.clone()),
            Arc::new(Quiet),
            events.clone(),
        );
        // 08:00 on 2026-12-19 in the person's zone.
        bot.set_clock(Arc::new(TestClock {
            base: "2026-12-18T23:00:00Z".parse().unwrap(),
            start: tokio::time::Instant::now(),
        }));
        bot.set_time_zone(TimeZone::fixed(tz::offset(9)));
        bot.set_list_times(vec![Time::constant(9, 0, 0, 0)]);
        bot.set_awaited(awaited::Settings {
            mail_dir: Some(maildir(name)),
            self_addrs: vec![ME.to_string()],
            days: 3,
        });
        bot.set_mail_interval(Duration::from_secs(7200));
        bot.set_handover_model(Some("m1".to_string()));
        let mailer = bot.clone();
        tokio::spawn(async move { mailer.mail_loop().await });
        // The mail loop writes the matter before the list time; the cap only catches a hang.
        let mut waited = 0;
        while matters(&events).is_empty() {
            waited += 1;
            assert!(waited < 10_000, "watchdog: no matter was written");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        // One call judged the thread; since kureha#140 the same loop may already have asked once
        // more, for the matter's draft (held by tests/draft_pass.rs).
        assert!(*calls.lock().unwrap() >= 1);
        let looper = bot.clone();
        let source = Arc::new(screen);
        tokio::spawn(async move { looper.morning_loop(source).await });
        let mut waited = 0;
        loop {
            if let Some(list) = discord
                .dms()
                .into_iter()
                .find(|t| t.contains("返信が必要なメール"))
            {
                return (list, events);
            }
            waited += 1;
            assert!(waited < 100_000, "watchdog: no morning list was sent");
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    })
}

#[test]
fn the_morning_list_names_an_open_matter() {
    for (name, screen) in [
        ("list-one", Screen::One),
        ("list-empty", Screen::Empty),
        ("list-down", Screen::Down),
    ] {
        let alone = !matches!(screen, Screen::One);
        let (list, events) = morning_with(name, screen);
        let lines: Vec<&str> = list.lines().collect();
        let at = lines
            .iter()
            .position(|l| *l == HEAD)
            .unwrap_or_else(|| panic!("{name}: no heading in {list}"));
        assert_eq!(lines[at + 1], LINE, "{name}: {list}");
        if alone {
            // The list goes out with the needs-reply section alone.
            assert_eq!(list, format!("{HEAD}\n{LINE}"), "{name}");
        }
        let (kind, row): (String, i64) = events
            .with_conn(|c| {
                c.query_row("SELECT kind, source_observation_id FROM matter", [], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })
            })
            .unwrap();
        assert_eq!(kind, "needs_reply");
        assert!(handed_ids(&events).contains(&row), "{name}");
        // Nothing is sent.
        let sends: i64 = events
            .with_conn(|c| c.query_row("SELECT COUNT(*) FROM send", [], |r| r.get(0)))
            .unwrap();
        assert_eq!(sends, 0, "{name}");
    }
}
