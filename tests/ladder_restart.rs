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

fn method_row(c: &Connection, version: i64, state: &str) {
    c.execute(
        "INSERT INTO method (account, name, version, kind, form, body, state, proposed_at)
         VALUES (1, 'polite', ?1, ?2, 'sample', 'b', ?3, ?4)",
        params![version, KIND, state, at(0).to_string()],
    )
    .unwrap();
}

#[test]
fn removing_the_last_method_starts_the_run_again() {
    let c = open("removed");
    method_row(&c, 1, "approved");
    ladder::methods_changed(&c, at(0)).unwrap();
    for n in 1..RISE_AFTER as i64 {
        sample(&c, n);
    }
    c.execute("UPDATE method SET state = 'retired'", [])
        .unwrap();
    ladder::methods_changed(&c, at(100)).unwrap();
    sample(&c, 101);
    assert_eq!(ladder::stage_of(&c, KIND).unwrap(), Stage::ShowOnly);
}

#[test]
fn a_first_method_after_an_empty_baseline_drops_a_delegated_kind() {
    let c = open("first");
    c.execute(
        "INSERT INTO kind_stage (account, kind, stage, since) VALUES (1, ?1, 'delegated', ?2)",
        params![KIND, at(0).to_string()],
    )
    .unwrap();
    assert_eq!(ladder::methods_changed(&c, at(1)).unwrap(), 0);
    method_row(&c, 1, "approved");
    assert_eq!(ladder::methods_changed(&c, at(2)).unwrap(), 1);
    assert_eq!(ladder::stage_of(&c, KIND).unwrap(), Stage::Delayed);
}

#[test]
fn a_kind_met_after_start_gets_its_baseline_when_it_comes_to_the_ladder() {
    let c = open("met-later");
    ladder::on_start(&c, &argv("a"), at(0)).unwrap();
    for n in 1..=2 * RISE_AFTER as i64 {
        sample_at(&c, n);
    }
    assert_eq!(ladder::stage_of(&c, KIND).unwrap(), Stage::Delegated);
    method_row(&c, 1, "approved");
    ladder::on_start(&c, &argv("a"), at(100)).unwrap();
    assert_eq!(ladder::stage_of(&c, KIND).unwrap(), Stage::Delayed);
}

/// A sample at the step the kind is at.
fn sample_at(c: &Connection, n: i64) {
    let stage = ladder::stage_of(c, KIND).unwrap();
    c.execute(
        "INSERT INTO track_record (account, kind, stage, edited, edit_amount, by, at)
         VALUES (1, ?1, ?2, 0, 0, 'screen', ?3)",
        params![KIND, stage.as_str(), at(n).to_string()],
    )
    .unwrap();
    ladder::settle(c, KIND, at(n)).unwrap();
}

#[test]
fn old_drafts_approved_after_a_change_do_not_count() {
    let c = open("old-drafts");
    ladder::model_changed(&c, &argv("a"), at(0)).unwrap();
    // Drafts written before the change, approved after it.
    let mut drafts = Vec::new();
    for n in 1..=RISE_AFTER as i64 {
        c.execute(
            "INSERT INTO draft (account, matter_id, body, recipients, written_at)
             VALUES (1, 1, 'b', '[]', ?1)",
            params![at(n).to_string()],
        )
        .unwrap();
        drafts.push(c.last_insert_rowid());
    }
    ladder::model_changed(&c, &argv("b"), at(100)).unwrap();
    for (i, d) in drafts.iter().enumerate() {
        let n = 101 + i as i64;
        c.execute(
            "INSERT INTO track_record (account, kind, draft_id, stage, edited, edit_amount, by, at)
             VALUES (1, ?1, ?2, 'show_only', 0, 0, 'screen', ?3)",
            params![KIND, d, at(n).to_string()],
        )
        .unwrap();
        ladder::settle(&c, KIND, at(n)).unwrap();
    }
    assert_eq!(ladder::stage_of(&c, KIND).unwrap(), Stage::ShowOnly);
}
