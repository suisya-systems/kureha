//! kureha#46: the reader accepts interface 3 of `makiba screen model` and refuses every other
//! number, interface 2 included, naming the number it got and the one it reads. The model is
//! built in memory from the real capture.

use kureha::{Error, screen};

const REAL: &str = include_str!("fixtures/screen_model_real.json");

fn with_interface(n: i64) -> String {
    let mut v: serde_json::Value = serde_json::from_str(REAL).unwrap();
    v["interface"] = serde_json::json!(n);
    v.to_string()
}

#[test]
fn a_model_of_interface_3_is_read() {
    let view = screen::read(&with_interface(3)).unwrap();
    assert_eq!(view.entries.len(), 5);
}

#[test]
fn interface_2_is_refused_naming_both_numbers() {
    let err = screen::read(&with_interface(2)).expect_err("refused");
    assert!(matches!(err, Error::Interface(Some(2))));
    let said = err.to_string();
    assert!(said.contains("interface 2"), "{said}");
    assert!(said.contains("reads interface 3"), "{said}");
}

#[test]
fn any_other_interface_is_refused_naming_the_number_read() {
    for n in [1, 4] {
        let err = screen::read(&with_interface(n)).expect_err("refused");
        assert!(matches!(err, Error::Interface(Some(m)) if m == n));
        let said = err.to_string();
        assert!(said.contains(&format!("interface {n}")), "{said}");
        assert!(said.contains("reads interface 3"), "{said}");
    }
}

#[test]
fn an_entry_without_a_text_version_is_not_read() {
    let mut v: serde_json::Value = serde_json::from_str(REAL).unwrap();
    let entries = v["model"]["answers"]["entries"].as_array_mut().unwrap();
    entries[0].as_object_mut().unwrap().remove("version");
    entries[1]["version"] = serde_json::json!(7);
    let view = screen::read(&v.to_string()).unwrap();
    assert_eq!(view.entries.len(), 3);
    assert!(view.entries.iter().all(|p| p.id != 21 && p.id != 22));
}
