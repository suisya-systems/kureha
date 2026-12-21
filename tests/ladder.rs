//! kureha#108: the step of a kind is computed from its track record. It rises only on unedited
//! samples, an edit under "show only" demotes nothing, an edit on a pulled-back sample under
//! "delegated" drops the kind one step, a model change drops every delegated kind one step, a
//! method change drops the kinds that use the method, and no model output can set a step.

use jiff::Timestamp;
use kureha::bot::ladder::{self, PULL_BACK_EVERY, RISE_AFTER, Stage};
use kureha::store;
use rusqlite::{Connection, params};
use std::path::{Path, PathBuf};

const KIND: &str = "Mail/Reply/1/OriginalParty/no-attachment/no-link";
const OTHER: &str = "Mail/Reply/1/OriginalParty/no-attachment/link";

fn at(n: i64) -> Timestamp {
    Timestamp::from_second(1_800_000_000 + n * 60).unwrap()
}

fn open(name: &str) -> Connection {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("ladder-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    store::open(&dir.join("kureha.db")).unwrap()
}

fn argv(s: &str) -> Vec<String> {
    vec![s.to_string(), "--print".to_string()]
}

/// One track row at `stage`, then what the approval act does after it.
fn sample(c: &Connection, kind: &str, stage: Stage, edited: bool, n: i64) {
    c.execute(
        "INSERT INTO track_record (account, kind, stage, edited, edit_amount, by, at)
         VALUES (1, ?1, ?2, ?3, ?4, 'screen', ?5)",
        params![
            kind,
            stage.as_str(),
            edited,
            i64::from(edited) * 4,
            at(n).to_string()
        ],
    )
    .unwrap();
    ladder::settle(c, kind, at(n)).unwrap();
}

fn put(c: &Connection, kind: &str, stage: Stage, n: i64) {
    c.execute(
        "INSERT INTO kind_stage (account, kind, stage, since) VALUES (1, ?1, ?2, ?3)
         ON CONFLICT (account, kind) DO UPDATE SET stage = ?2, since = ?3",
        params![kind, stage.as_str(), at(n).to_string()],
    )
    .unwrap();
}

// ---- the declared test ----

#[test]
fn changed_model_command_drops_delegated_one_step() {
    let c = open("model");
    put(&c, KIND, Stage::Delegated, 0);
    put(&c, OTHER, Stage::Delayed, 0);

    // The first command seen is only kept.
    assert_eq!(ladder::model_changed(&c, &argv("a"), at(1)).unwrap(), 0);
    assert_eq!(ladder::stage_of(&c, KIND).unwrap(), Stage::Delegated);
    // The same command again changes nothing.
    assert_eq!(ladder::model_changed(&c, &argv("a"), at(2)).unwrap(), 0);
    assert_eq!(ladder::stage_of(&c, KIND).unwrap(), Stage::Delegated);

    // A changed one drops the delegated kind one step, and only that kind.
    assert_eq!(ladder::model_changed(&c, &argv("b"), at(3)).unwrap(), 1);
    assert_eq!(ladder::stage_of(&c, KIND).unwrap(), Stage::Delayed);
    assert_eq!(ladder::stage_of(&c, OTHER).unwrap(), Stage::Delayed);
    // It is not dropped again by the same command.
    assert_eq!(ladder::model_changed(&c, &argv("b"), at(4)).unwrap(), 0);
    assert_eq!(ladder::stage_of(&c, KIND).unwrap(), Stage::Delayed);
}

// ---- the rest of the definition of done ----

#[test]
fn every_kind_starts_at_show_only_and_rises_only_on_unedited_samples() {
    let c = open("rise");
    assert_eq!(ladder::stage_of(&c, KIND).unwrap(), Stage::ShowOnly);
    // Edits under "show only" are the record and demote nothing, but end the run.
    for n in 0..RISE_AFTER as i64 - 1 {
        sample(&c, KIND, Stage::ShowOnly, false, n);
    }
    assert_eq!(ladder::stage_of(&c, KIND).unwrap(), Stage::ShowOnly);
    sample(&c, KIND, Stage::ShowOnly, true, 10);
    assert_eq!(ladder::stage_of(&c, KIND).unwrap(), Stage::ShowOnly);
    for n in 0..RISE_AFTER as i64 - 1 {
        sample(&c, KIND, Stage::ShowOnly, false, 20 + n);
        assert_eq!(ladder::stage_of(&c, KIND).unwrap(), Stage::ShowOnly);
    }
    sample(&c, KIND, Stage::ShowOnly, false, 30);
    assert_eq!(ladder::stage_of(&c, KIND).unwrap(), Stage::Delayed);
    // The other kind is untouched.
    assert_eq!(ladder::stage_of(&c, OTHER).unwrap(), Stage::ShowOnly);
    // The next step needs a run of its own at that step.
    for n in 0..RISE_AFTER as i64 {
        assert_eq!(ladder::stage_of(&c, KIND).unwrap(), Stage::Delayed);
        sample(&c, KIND, Stage::Delayed, false, 40 + n);
    }
    assert_eq!(ladder::stage_of(&c, KIND).unwrap(), Stage::Delegated);
}

#[test]
fn an_edit_on_a_pulled_back_sample_drops_a_delegated_kind_one_step() {
    let c = open("pulled");
    put(&c, KIND, Stage::Delegated, 0);
    sample(&c, KIND, Stage::Delegated, false, 1);
    assert_eq!(ladder::stage_of(&c, KIND).unwrap(), Stage::Delegated);
    sample(&c, KIND, Stage::Delegated, true, 2);
    assert_eq!(ladder::stage_of(&c, KIND).unwrap(), Stage::Delayed);
}

#[test]
fn every_few_sends_one_is_pulled_back() {
    let c = open("pull");
    put(&c, KIND, Stage::Delegated, 0);
    let send = |n: i64| {
        c.execute(
            "INSERT INTO send (account, approval_id, kind, connector, operation, state,
                               queued_at, send_after)
             VALUES (1, ?1, ?2, 'mail', 'reply', 'sent', ?3, ?3)",
            params![n, KIND, at(n).to_string()],
        )
        .unwrap();
    };
    for n in 1..PULL_BACK_EVERY as i64 {
        send(n);
        assert!(!ladder::pull_back_due(&c, KIND).unwrap());
    }
    send(PULL_BACK_EVERY as i64);
    assert!(ladder::pull_back_due(&c, KIND).unwrap());
    // Once the sample came back, the count starts again.
    sample(&c, KIND, Stage::Delegated, false, 50);
    assert!(!ladder::pull_back_due(&c, KIND).unwrap());
    // A kind at another step has none due.
    assert!(!ladder::pull_back_due(&c, OTHER).unwrap());
}

#[test]
fn a_changed_method_drops_only_the_kinds_that_use_it() {
    let c = open("method");
    let method = |name: &str, version: i64, kind: &str| {
        c.execute(
            "INSERT INTO method (account, name, version, kind, form, body, state, proposed_at)
             VALUES (1, ?1, ?2, ?3, 'sample', 'b', 'approved', ?4)",
            params![name, version, kind, at(0).to_string()],
        )
        .unwrap();
    };
    put(&c, KIND, Stage::Delegated, 0);
    put(&c, OTHER, Stage::Delegated, 0);
    method("polite", 1, KIND);
    // The first set seen is a baseline.
    assert_eq!(ladder::methods_changed(&c, at(1)).unwrap(), 0);
    assert_eq!(ladder::methods_changed(&c, at(2)).unwrap(), 0);
    method("polite", 2, KIND);
    assert_eq!(ladder::methods_changed(&c, at(3)).unwrap(), 1);
    assert_eq!(ladder::stage_of(&c, KIND).unwrap(), Stage::Delayed);
    assert_eq!(ladder::stage_of(&c, OTHER).unwrap(), Stage::Delegated);
    assert_eq!(ladder::methods_changed(&c, at(4)).unwrap(), 0);
}

fn rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for e in std::fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if p.is_dir() {
            rs_files(&p, out);
        } else if p.extension().is_some_and(|x| x == "rs") {
            out.push(p);
        }
    }
}

#[test]
fn only_the_ladder_module_writes_a_step() {
    let mut files = Vec::new();
    rs_files(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
        &mut files,
    );
    for f in files {
        let text = std::fs::read_to_string(&f).unwrap();
        let writes = text.contains("INTO kind_stage") || text.contains("UPDATE kind_stage");
        assert_eq!(writes, f.ends_with("bot/ladder.rs"), "{}", f.display());
    }
}

// ---- kureha#110: absence and irreversible acts ----

fn absence(c: &Connection, starts: i64, ends: Option<i64>) {
    c.execute(
        "INSERT INTO absence (account, starts_at, ends_at, written_by) VALUES (1, ?1, ?2, 'person')",
        params![at(starts).to_string(), ends.map(|e| at(e).to_string())],
    )
    .unwrap();
}

#[test]
fn absence_blocks_delegated() {
    let c = open("absence");
    put(&c, KIND, Stage::Delegated, 0);
    put(&c, OTHER, Stage::Delayed, 0);
    assert_eq!(
        ladder::effective_stage(&c, KIND, at(1)).unwrap(),
        Stage::Delegated
    );
    absence(&c, 5, Some(20));
    // Before it starts, nothing changes.
    assert_eq!(
        ladder::effective_stage(&c, KIND, at(4)).unwrap(),
        Stage::Delegated
    );
    // While it is current, every kind is "show only", whatever its record.
    for k in [KIND, OTHER, "Mail/Reply/1/NewRecipient/no-attachment/link"] {
        assert_eq!(
            ladder::effective_stage(&c, k, at(10)).unwrap(),
            Stage::ShowOnly
        );
    }
    assert!(!ladder::pull_back_due_at(&c, KIND, at(10)).unwrap());
    // The earned step is kept.
    assert_eq!(ladder::stage_of(&c, KIND).unwrap(), Stage::Delegated);
    // When it ends, the kinds return to the step their record gives.
    assert_eq!(
        ladder::effective_stage(&c, KIND, at(20)).unwrap(),
        Stage::Delegated
    );
    assert_eq!(
        ladder::effective_stage(&c, OTHER, at(21)).unwrap(),
        Stage::Delayed
    );
    // An absence with no end is current until it is ended.
    absence(&c, 30, None);
    assert_eq!(
        ladder::effective_stage(&c, KIND, at(500)).unwrap(),
        Stage::ShowOnly
    );
}

#[test]
fn an_irreversible_kind_never_rises_and_needs_the_screen() {
    let c = open("irreversible");
    let del = "Document/Delete/1/OriginalParty/no-attachment/no-link";
    assert!(ladder::is_irreversible(del));
    assert!(!ladder::is_irreversible(KIND));
    for n in 0..RISE_AFTER as i64 * 3 {
        sample(&c, del, Stage::ShowOnly, false, n);
    }
    assert_eq!(ladder::stage_of(&c, del).unwrap(), Stage::ShowOnly);
    // Even a stored step cannot lift it.
    put(&c, del, Stage::Delegated, 0);
    assert_eq!(
        ladder::effective_stage(&c, del, at(100)).unwrap(),
        Stage::ShowOnly
    );
    assert!(!ladder::pull_back_due_at(&c, del, at(100)).unwrap());
}
