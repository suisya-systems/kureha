//! kureha#108: a model or method change starts the run of unedited samples again, so samples
//! made under the old model or methods do not count toward the next rise.

use jiff::Timestamp;
use kureha::bot::ladder::{self, RISE_AFTER, Stage};
use kureha::store;
use rusqlite::{Connection, params};
use std::path::PathBuf;

const KIND: &str = "Mail/Reply/1/OriginalParty/no-attachment/no-link";

fn at(n: i64) -> Timestamp {
    Timestamp::from_second(1_800_000_000 + n * 60).unwrap()
}

fn open(name: &str) -> Connection {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("ladder-restart-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    store::open(&dir.join("kureha.db")).unwrap()
}

fn sample(c: &Connection, n: i64) {
    c.execute(
        "INSERT INTO track_record (account, kind, stage, edited, edit_amount, by, at)
         VALUES (1, ?1, 'show_only', 0, 0, 'screen', ?2)",
        params![KIND, at(n).to_string()],
    )
    .unwrap();
    ladder::settle(c, KIND, at(n)).unwrap();
}

fn argv(s: &str) -> Vec<String> {
    vec![s.to_string()]
}

#[test]
fn a_model_change_starts_the_run_again() {
    let c = open("model");
    ladder::model_changed(&c, &argv("a"), at(0)).unwrap();
    for n in 1..RISE_AFTER as i64 {
        sample(&c, n);
    }
    ladder::model_changed(&c, &argv("b"), at(100)).unwrap();
    // One more unedited sample would have made the run long enough under the old model.
    sample(&c, 101);
    assert_eq!(ladder::stage_of(&c, KIND).unwrap(), Stage::ShowOnly);
    for n in 2..=RISE_AFTER as i64 {
        sample(&c, 100 + n);
    }
    assert_eq!(ladder::stage_of(&c, KIND).unwrap(), Stage::Delayed);
}

#[test]
fn a_method_change_starts_the_run_of_its_kind_again() {
    let c = open("method");
    let method = |version: i64| {
        c.execute(
            "INSERT INTO method (account, name, version, kind, form, body, state, proposed_at)
             VALUES (1, 'polite', ?1, ?2, 'sample', 'b', 'approved', ?3)",
            params![version, KIND, at(0).to_string()],
        )
        .unwrap();
    };
    method(1);
    ladder::methods_changed(&c, at(0)).unwrap();
    for n in 1..RISE_AFTER as i64 {
        sample(&c, n);
    }
    method(2);
    ladder::methods_changed(&c, at(100)).unwrap();
    sample(&c, 101);
    assert_eq!(ladder::stage_of(&c, KIND).unwrap(), Stage::ShowOnly);
}
