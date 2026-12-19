//! kureha#113: the reader accepts interface 2 and interface 3 of `makiba screen model`, and
//! refuses any other number, naming the numbers it accepts. The interface 3 model is built in
//! memory from the real capture (its bytes stay as they are); the new `blocked_by` field is
//! ignored here.

use kureha::{Error, screen};

const REAL: &str = include_str!("fixtures/screen_model_real.json");

fn with_interface(n: i64) -> String {
    let mut v: serde_json::Value = serde_json::from_str(REAL).unwrap();
    v["interface"] = serde_json::json!(n);
    v.to_string()
}

#[test]
fn a_model_of_interface_3_reads_the_same_as_the_same_model_at_2() {
    let two = screen::read(&with_interface(2)).unwrap();
    let three = screen::read(&with_interface(3)).unwrap();
    assert_eq!(two, three);
    assert_eq!(three.entries.len(), 1);
}

#[test]
fn interface_3_rows_carrying_blocked_by_are_read_with_the_field_ignored() {
    let mut v: serde_json::Value = serde_json::from_str(&with_interface(3)).unwrap();
    let rows = v["model"]["ready"]["not_ready"].as_array_mut().unwrap();
    for row in rows.iter_mut() {
        row["blocked_by"] =
            serde_json::json!([{"repo": "makiba", "issue": 1, "open": true, "alone": false}]);
    }
    let with = screen::read(&v.to_string()).unwrap();
    assert_eq!(with, screen::read(&with_interface(2)).unwrap());
}

#[test]
fn any_other_interface_is_refused_naming_the_numbers_read() {
    for n in [1, 4] {
        let err = screen::read(&with_interface(n)).expect_err("refused");
        assert!(matches!(err, Error::Interface(Some(m)) if m == n));
        let said = err.to_string();
        assert!(said.contains(&format!("interface {n}")), "{said}");
        assert!(said.contains("interfaces 2 and 3"), "{said}");
    }
}
