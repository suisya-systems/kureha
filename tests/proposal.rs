//! A proposal from the AI is read through a schema, and every observation id in it is checked
//! against the set handed over (Issue #34).

use kureha::proposal::{self, Checked, Dropped, Proposal, Reason};
use proptest::prelude::*;
use std::collections::BTreeSet;
use std::process::Command;

fn proposal(ids: Vec<i64>) -> Proposal {
    Proposal {
        decide: "merge the fix".into(),
        why_now: "it unblocks two tasks".into(),
        observation_ids: ids,
    }
}

/// A handed set, the current set within it, and one id outside the handed set.
fn sets() -> impl Strategy<Value = (BTreeSet<i64>, BTreeSet<i64>, i64)> {
    prop::collection::btree_set(any::<i64>(), 0..32)
        .prop_flat_map(|handed| {
            let current = prop::sample::subsequence(
                handed.iter().copied().collect::<Vec<_>>(),
                0..=handed.len(),
            );
            let outside = any::<i64>().prop_filter("outside the handed set", {
                let handed = handed.clone();
                move |id| !handed.contains(id)
            });
            (Just(handed), current, outside)
        })
        .prop_map(|(handed, current, outside)| (handed, current.into_iter().collect(), outside))
}

proptest! {
    #[test]
    fn proposal_with_an_id_outside_the_handed_set_is_dropped(
        (handed, current, outside) in sets(),
        before in 0usize..8,
    ) {
        // The outside id sits among handed and current ids, at any place.
        let mut ids: Vec<i64> = current.iter().copied().take(before).collect();
        ids.push(outside);
        ids.extend(current.iter().copied().skip(before));
        let good = proposal(current.iter().copied().collect());
        let bad = proposal(ids);

        let checked = proposal::check(vec![bad.clone(), good.clone()], &handed, &current);

        prop_assert_eq!(
            checked,
            Checked {
                kept: vec![good],
                dropped: vec![Dropped { proposal: bad, reason: Reason::NotHanded(outside) }],
            }
        );
    }

    #[test]
    fn proposal_with_a_handed_id_no_longer_current_is_dropped(
        handed in prop::collection::btree_set(any::<i64>(), 1..32),
        pick in any::<prop::sample::Index>(),
    ) {
        let gone = *pick.get(&handed.iter().copied().collect::<Vec<_>>());
        let current: BTreeSet<i64> = handed.iter().copied().filter(|id| *id != gone).collect();
        let bad = proposal(handed.iter().copied().collect());

        let checked = proposal::check(vec![bad.clone()], &handed, &current);

        prop_assert_eq!(
            checked,
            Checked {
                kept: vec![],
                dropped: vec![Dropped { proposal: bad, reason: Reason::NotCurrent(gone) }],
            }
        );
    }
}

#[test]
fn a_field_the_schema_does_not_name_is_refused() {
    let good = r#"[{"decide": "merge the fix", "why_now": "it unblocks two tasks",
        "observation_ids": [1, 2]}]"#;
    assert_eq!(proposal::read(good).unwrap(), vec![proposal(vec![1, 2])]);
    for extra in ["approved", "permission", "recipient", "deadline", "count"] {
        let text = format!(
            r#"[{{"decide": "d", "why_now": "w", "observation_ids": [1], "{extra}": true}}]"#
        );
        let err = proposal::read(&text).unwrap_err().to_string();
        assert!(err.contains("unknown field"), "{extra}: {err}");
    }
}

#[test]
fn kureha_schema_proposal_prints_the_three_fields_and_no_other() {
    // A test fixture: it runs the built kureha binary, not product code (kureha#63).
    #[allow(clippy::disallowed_methods)]
    let out = Command::new(env!("CARGO_BIN_EXE_kureha"))
        .args(["schema", "proposal"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let printed: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(printed, proposal::schema());

    let names: BTreeSet<&str> = printed["properties"]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        names,
        BTreeSet::from(["decide", "why_now", "observation_ids"])
    );
    let required: BTreeSet<&str> = printed["required"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(required, names);
    assert_eq!(printed["additionalProperties"], serde_json::json!(false));
}
