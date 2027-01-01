//! The shape of makiba's `makiba screen model` output (kureha#20): `{"interface": N, "model":
//! {...}}`, everything kureha reads under `"model"`. The fixture is the output of `makiba screen
//! model --sample` of makiba 0.7.0 (interface 3), its prose replaced by `<text>`.

use kureha::{Error, order, screen};
use std::path::Path;

const REAL: &str = include_str!("fixtures/screen_model_real.json");

#[test]
fn a_real_output_yields_its_pending_entries_of_every_list() {
    let pending = screen::parse(REAL).unwrap();
    assert_eq!(pending.len(), 5, "{pending:?}");
    let p = &pending[0];
    assert_eq!(p.part, "answer");
    assert_eq!(p.id, 21);
    assert_eq!(p.task_id.as_deref(), Some("r1-14"));
    assert_eq!(p.project.as_deref(), Some("sample-a"));
    assert_eq!(p.recommended_answer.as_deref(), Some("yes"));
    assert_eq!(p.stop_kind.as_deref(), Some("design"));
    assert_eq!(p.age_s, Some(1800));
    let parts: Vec<&str> = pending.iter().map(|p| p.part).collect();
    assert_eq!(
        parts,
        vec!["answer", "answer", "answer", "merge", "hand_merge"]
    );
}

#[test]
fn the_version_and_the_asked_time_are_the_ones_makiba_states() {
    let pending = screen::parse(REAL).unwrap();
    assert_eq!(pending[0].version, "16c185de134d083e");
    assert_eq!(
        pending[0].asked_at,
        Some("2026-11-24T09:30:00Z".parse().unwrap())
    );
    assert_eq!(pending[3].version, "8334144af6501ebd");
}

#[test]
fn a_real_output_gives_its_not_ready_list_with_the_blockers_makiba_states() {
    let view = screen::read(REAL).unwrap();
    let not_ready = view.not_ready.expect("ready.not_ready is read");
    assert_eq!(not_ready.len(), 1);
    assert_eq!(not_ready[0].r#ref.as_deref(), Some("sample-a#41"));
    assert_eq!(not_ready[0].kind.as_deref(), Some("blocked"));
    assert_eq!(
        not_ready[0].blocked_by,
        Some(vec![screen::Blocker {
            repo: "sample-org/sample-a".to_string(),
            issue: 9,
            open: true,
            alone: true,
        }])
    );
}

#[test]
fn kureha_order_lists_the_pending_entries_of_a_real_output() {
    let text = order::render(&screen::read(REAL).unwrap());
    assert!(!text.contains("(nothing pending)"), "{text}");
    assert!(text.contains("#21"), "{text}");
}

#[test]
fn an_output_without_a_model_part_is_refused_not_read_as_empty() {
    let flat = r#"{"interface": 3, "answers": {"entries": [{"id": 1}]}}"#;
    let err = screen::read(flat).expect_err("refused");
    let said = err.to_string();
    assert!(said.contains("model"), "{said}");
    assert!(said.contains("interface 3"), "{said}");
}

#[test]
fn an_output_of_another_interface_says_which_one_it_got_and_which_it_reads() {
    let other = r#"{"interface": 4, "model": {}}"#;
    let err = screen::read(other).expect_err("refused");
    assert!(matches!(err, Error::Interface(Some(4))));
    let said = err.to_string();
    assert!(said.contains("interface 4"), "{said}");
    assert!(said.contains("reads interface 3"), "{said}");
}

#[test]
fn every_screen_fixture_carries_its_capture_line_and_the_wrapper() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let mut seen = 0;
    for entry in std::fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let name = path.file_name().unwrap().to_string_lossy().to_string();
        let value: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let line = value
            .get("_captured")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        assert!(
            line.contains("makiba") && line.contains("20"),
            "{name} has no capture line (makiba version, date): {line:?}"
        );
        assert!(
            value.get("model").is_some_and(|m| m.is_object()),
            "{name} has no \"model\" object"
        );
        assert!(value.get("interface").is_some(), "{name} has no interface");
        seen += 1;
    }
    assert!(seen >= 1);
}

/// Fields `src/makiba/screen.rs` reads that no real capture carries yet: they exist only in fixtures
/// whose `_captured` line says "set by hand". Each names the work that will make it real.
const ONLY_IN_HAND_SET_FIXTURES: &[(&str, &str)] = &[
    (
        "number",
        // The sample of `makiba screen model --sample` states no issue on its answer entries, so the
        // `number` of an entry's `issue` object is in the fixtures set by hand only.
        "follow-up: capture a real output with an answer entry that names its issue",
    ),
    // Of `explain.asked` and `explain.explained`, which are null in every capture (kureha#276).
    (
        "at",
        "follow-up: capture a real output with an answer entry that was explained",
    ),
    (
        "text",
        "follow-up: capture a real output with an answer entry that was explained",
    ),
];

/// Every field name `src/makiba/screen.rs` reads: the fields of its serde structs and each literal
/// key given to `.get("...")`.
fn fields_read() -> std::collections::BTreeSet<String> {
    let reader = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/makiba/screen.rs");
    assert!(reader.is_file(), "src/makiba/screen.rs is not there");
    let src = std::fs::read_to_string(reader).unwrap();
    let mut out = std::collections::BTreeSet::new();
    for name in ["Output", "Model", "Answers", "Entry"] {
        let head = format!("struct {name} {{");
        let at = src
            .find(&head)
            .unwrap_or_else(|| panic!("no struct {name}"));
        let body = &src[at + head.len()..];
        let body = &body[..body.find("\n}").unwrap()];
        for line in body.lines() {
            let line = line.trim();
            if line.starts_with("//") || line.starts_with('#') || line.is_empty() {
                continue;
            }
            let field = line
                .split(':')
                .next()
                .unwrap()
                .trim()
                .trim_start_matches("r#");
            out.insert(field.to_string());
        }
    }
    for part in src.split(".get(\"").skip(1) {
        out.insert(part.split('"').next().unwrap().to_string());
    }
    out
}

fn keys_of(value: &serde_json::Value, into: &mut std::collections::BTreeSet<String>) {
    match value {
        serde_json::Value::Object(o) => {
            for (k, v) in o {
                into.insert(k.clone());
                keys_of(v, into);
            }
        }
        serde_json::Value::Array(a) => a.iter().for_each(|v| keys_of(v, into)),
        _ => {}
    }
}

#[test]
fn every_field_read_is_in_a_real_capture() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let (mut real, mut by_hand) = (Default::default(), Default::default());
    for entry in std::fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let value: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let hand = value
            .get("_captured")
            .and_then(|v| v.as_str())
            .is_some_and(|l| l.contains("set by hand"));
        keys_of(&value, if hand { &mut by_hand } else { &mut real });
    }
    let read = fields_read();
    // The reader must be seen to find fields at all.
    assert!(
        read.contains("task_id") && read.contains("blocked_by"),
        "{read:?}"
    );
    let missing: Vec<&String> = read
        .iter()
        .filter(|f| !real.contains(*f) && !ONLY_IN_HAND_SET_FIXTURES.iter().any(|(a, _)| a == f))
        .collect();
    assert!(
        missing.is_empty(),
        "read by src/makiba/screen.rs but in no real capture (and not in the allow-list): {missing:?}"
    );
    for (field, issue) in ONLY_IN_HAND_SET_FIXTURES {
        assert!(
            !real.contains(*field),
            "{field} is in a real capture: drop it from the allow-list"
        );
        assert!(by_hand.contains(*field), "{field} is in no fixture at all");
        assert!(!issue.is_empty(), "{field} names no Issue");
    }
}
