//! The shape of makiba's `makiba screen model` output (kureha#20): `{"interface": N, "model":
//! {...}}`, everything kureha reads under `"model"`. The fixture is a real capture of makiba 0.6.0
//! with one pending entry, its prose replaced by `<text>` and its account and project names by
//! stand-ins.

use kureha::{Error, order, screen};
use std::path::Path;

const REAL: &str = include_str!("fixtures/screen_model_real.json");

#[test]
fn a_real_output_with_one_pending_entry_yields_one_pending_entry() {
    let pending = screen::parse(REAL).unwrap();
    assert_eq!(pending.len(), 1, "{pending:?}");
    let p = &pending[0];
    assert_eq!(p.part, "answer");
    assert_eq!(p.id, 1424);
    assert_eq!(p.task_id.as_deref(), Some("r228-2327"));
    assert_eq!(p.project.as_deref(), Some("makiba"));
    assert_eq!(p.recommended_answer.as_deref(), Some("yes"));
    assert_eq!(p.stop_kind.as_deref(), Some("design"));
    assert_eq!(p.age_s, Some(17));
}

#[test]
fn the_entrys_issue_is_its_ref_though_the_real_output_states_it_as_an_object() {
    let pending = screen::parse(REAL).unwrap();
    assert_eq!(pending[0].issue.as_deref(), Some("makiba#2327"));
}

#[test]
fn a_real_output_gives_its_not_ready_list() {
    let view = screen::read(REAL).unwrap();
    let not_ready = view.not_ready.expect("ready.not_ready is read");
    assert_eq!(not_ready.len(), 5);
    assert_eq!(not_ready[0].r#ref.as_deref(), Some("makiba#2292"));
    assert_eq!(not_ready[0].kind.as_deref(), Some("blocked"));
}

#[test]
fn kureha_order_lists_the_pending_entry_of_a_real_output() {
    let text = order::render(&screen::read(REAL).unwrap());
    assert!(!text.contains("(nothing pending)"), "{text}");
    assert!(text.contains("#1424"), "{text}");
}

#[test]
fn an_output_without_a_model_part_is_refused_not_read_as_empty() {
    let flat = r#"{"interface": 2, "answers": {"entries": [{"id": 1}]}}"#;
    let err = screen::read(flat).expect_err("refused");
    let said = err.to_string();
    assert!(said.contains("model"), "{said}");
    assert!(said.contains("interface 2"), "{said}");
}

#[test]
fn an_output_of_another_interface_says_which_one_it_got_and_which_it_reads() {
    let other = r#"{"interface": 4, "model": {}}"#;
    let err = screen::read(other).expect_err("refused");
    assert!(matches!(err, Error::Interface(Some(4))));
    let said = err.to_string();
    assert!(said.contains("interface 4"), "{said}");
    assert!(said.contains("reads interfaces 2 and 3"), "{said}");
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

/// Fields `src/screen.rs` reads that no real capture carries yet: they exist only in fixtures
/// whose `_captured` line says "set by hand". Each names the work that will make it real.
const ONLY_IN_HAND_SET_FIXTURES: &[(&str, &str)] = &[(
    "hand_merges",
    // makiba sends it only when it has something to say. The Issue is the follow-up "Capture a
    // real `makiba screen model` with a hand merge pending"; its number goes here once filed.
    "follow-up: capture a real output with a hand merge pending",
)];

/// Every field name `src/screen.rs` reads: the fields of its serde structs and each literal key
/// given to `.get("...")`.
fn fields_read() -> std::collections::BTreeSet<String> {
    let src = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/screen.rs"))
        .unwrap();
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
        read.contains("task_id") && read.contains("reason"),
        "{read:?}"
    );
    let missing: Vec<&String> = read
        .iter()
        .filter(|f| !real.contains(*f) && !ONLY_IN_HAND_SET_FIXTURES.iter().any(|(a, _)| a == f))
        .collect();
    assert!(
        missing.is_empty(),
        "read by src/screen.rs but in no real capture (and not in the allow-list): {missing:?}"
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
