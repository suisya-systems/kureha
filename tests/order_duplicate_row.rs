//! A not-ready item listed twice is one piece of work, but a row whose `blocked_by` makiba did not
//! read makes every count not known wherever it stands in the list.

use kureha::{order, screen};

fn view(rows: &str) -> screen::View {
    screen::read(&format!(
        r#"{{"interface": 3, "model": {{
            "answers": {{"entries": [
                {{"id": 1, "version": "v1", "project": "a", "age_s": 5,
                  "issue": {{"repo": "o/a", "number": 11}}}}
            ]}},
            "ready": {{"not_ready": [{rows}]}}}}}}"#
    ))
    .unwrap()
}

const READABLE: &str =
    r#"{"ref": "a#30", "blocked_by": [{"repo": "o/a", "issue": 11, "open": true, "alone": true}]}"#;
const NULL: &str = r#"{"ref": "a#30", "blocked_by": null}"#;

#[test]
fn a_null_blocked_by_makes_the_counts_not_known_in_either_order_of_a_duplicate() {
    for rows in [format!("{READABLE},{NULL}"), format!("{NULL},{READABLE}")] {
        let all = order::items(&view(&rows));
        assert_eq!(all[0].affects, None, "{rows}");
        assert_eq!(all[0].alone, None, "{rows}");
    }
}
