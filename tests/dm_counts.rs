//! kureha#26: the pending DM's heading says both how many entries are new and how many are
//! pending now, and the second number is the number of entries the list holds.

use kureha::bot::pending_message;
use kureha::screen;

fn screen_of(ids: &[i64]) -> String {
    let list: Vec<String> = ids
        .iter()
        .map(|id| {
            format!(
                r#"{{"id": {id}, "version": "v{id}", "task_id": "r1-{id}", "project": "a", "age_s": 60, "recommended_answer": "yes"}}"#
            )
        })
        .collect();
    format!(
        r#"{{"interface": 3, "model": {{"answers": {{"entries": [{}]}}}}}}"#,
        list.join(",")
    )
}

#[test]
fn one_old_and_two_new_entries_are_headed_two_new_and_three_in_all() {
    // One entry was known already; two are new; the list holds all three.
    let view = screen::read(&screen_of(&[1, 2, 3])).unwrap();
    let m = pending_message(&view, 2);
    let head = m.text.lines().next().unwrap();
    assert!(head.contains("新しい判断待ちが2件"), "{head}");
    assert!(head.contains("現在の判断待ちは全部で3件"), "{head}");
    let listed = m.text.lines().filter(|l| l.contains(" #")).count();
    assert_eq!(listed, 3, "{}", m.text);
}

#[test]
fn the_total_is_the_listed_entries_even_when_all_are_new() {
    let view = screen_of(&[7]);
    let m = pending_message(&screen::read(&view).unwrap(), 1);
    let head = m.text.lines().next().unwrap();
    assert!(head.contains("新しい判断待ちが1件"), "{head}");
    assert!(head.contains("全部で1件"), "{head}");
}
