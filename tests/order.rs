//! The ordering experiment (kureha#2, slice (a) and (b)): the same pending list by arrival, and
//! ranked by what each entry unblocks, read from stand-in `makiba screen model` outputs.

use kureha::{order, screen, store};

const MAIN: &str = include_str!("fixtures/order_screen.json");
const NO_READY: &str = include_str!("fixtures/order_screen_no_ready.json");
const ODD_REASON: &str = include_str!("fixtures/order_screen_odd_reason.json");
const NO_REASON: &str = include_str!("fixtures/order_screen_no_reason.json");

fn items(text: &str) -> Vec<order::Item> {
    order::items(&screen::read(text).unwrap())
}

fn ids(items: &[order::Item]) -> Vec<i64> {
    items.iter().map(|i| i.pending.id).collect()
}

fn item(items: &[order::Item], id: i64) -> &order::Item {
    items.iter().find(|i| i.pending.id == id).unwrap()
}

/// The text of one field of an entry's line: what follows `key` up to the next field gap.
fn field<'a>(line: &'a str, key: &str) -> &'a str {
    let start = line
        .find(key)
        .unwrap_or_else(|| panic!("no {key:?} in {line:?}"))
        + key.len();
    let rest = &line[start..];
    rest.split("   ").next().unwrap().trim_end()
}

fn assert_not_known(it: &order::Item) {
    assert_eq!(it.affects, None, "entry {}", it.pending.id);
    assert_eq!(it.alone, None, "entry {}", it.pending.id);
    let line = order::line(it);
    assert_eq!(field(&line, "affects: "), "not known", "{line}");
    assert_eq!(
        field(&line, "alone makes startable: "),
        "not known",
        "{line}"
    );
}

#[test]
fn arrival_order_is_oldest_ask_first() {
    let all = items(MAIN);
    assert_eq!(
        ids(&order::arrival(&all)),
        vec![203, 205, 207, 202, 201, 204, 206, 208]
    );
}

#[test]
fn affects_and_alone_makes_startable_are_counted_apart() {
    let all = items(MAIN);
    // 201 is example/alpha#11: open blocker of alpha#30, #31 and #35.
    assert_eq!(item(&all, 201).affects, Some(3));
    // 202 is alpha#12: nothing waits on it, which is known and is 0.
    assert_eq!(item(&all, 202).affects, Some(0));
    assert_eq!(item(&all, 202).alone, Some(0));
    // 204 is alpha#20, stated by its issue; its task id has no number.
    assert_eq!(item(&all, 204).affects, Some(2));
    assert_eq!(item(&all, 204).alone, Some(2));
    // 207 is alpha#13: it holds #31 only together with #11.
    assert_eq!(item(&all, 207).affects, Some(1));
    assert_eq!(item(&all, 207).alone, Some(0));
    // 208 is gamma#14.
    assert_eq!(item(&all, 208).affects, Some(1));
    assert_eq!(item(&all, 208).alone, Some(1));

    let line = order::line(item(&all, 201));
    assert_eq!(field(&line, "affects: "), "3", "{line}");
    assert_eq!(field(&line, "alone makes startable: "), "2", "{line}");
    let line = order::line(item(&all, 202));
    assert_eq!(field(&line, "affects: "), "0", "{line}");
    assert_eq!(field(&line, "alone makes startable: "), "0", "{line}");
}

#[test]
fn alone_counts_only_rows_whose_single_open_blocker_is_this_entry() {
    let all = items(MAIN);
    // alpha#30 and alpha#35 are held by #11 alone (#35 also lists a closed blocker, which does not
    // count); alpha#31 is held by #11 and #13 together: makiba states `alone: false` for both.
    assert_eq!(item(&all, 201).affects, Some(3));
    assert_eq!(item(&all, 201).alone, Some(2));
    assert_eq!(item(&all, 207).affects, Some(1));
    assert_eq!(item(&all, 207).alone, Some(0));
}

/// An answer entry that states its issue, as makiba does, and a `ready` part with these rows.
fn small(rows: &str, age_s: i64) -> String {
    format!(
        r#"{{"interface": 3, "model": {{
            "answers": {{"entries": [
                {{"id": 1, "version": "v1", "project": "a", "age_s": {age_s},
                  "issue": {{"repo": "o/a", "number": 11}}}},
                {{"id": 2, "version": "v2", "project": "a", "age_s": 5,
                  "issue": {{"repo": "o/a", "number": 12}}}}
            ]}},
            "ready": {{"not_ready": [{rows}]}}}}}}"#
    )
}

#[test]
fn an_item_listed_twice_is_counted_once_and_a_negative_age_is_now() {
    let row = r#"{"ref": "a#30", "blocked_by": [{"repo": "o/a", "issue": 11, "open": true, "alone": true}]}"#;
    let all = items(&small(&format!("{row},{row}"), -5));
    assert_eq!(all[0].affects, Some(1));
    assert_eq!(all[0].alone, Some(1));
    assert!(
        order::line(&all[0]).contains("asked 0s ago"),
        "{}",
        order::line(&all[0])
    );
}

#[test]
fn a_row_makiba_says_another_cause_also_holds_back_is_not_counted_alone() {
    let all = items(&small(
        r#"{"ref": "a#30", "blocked_by": [{"repo": "o/a", "issue": 11, "open": true, "alone": false}]},
           {"ref": "a#31", "blocked_by": [{"repo": "o/a", "issue": 12, "open": true, "alone": true}]}"#,
        5,
    ));
    // a#11 affects a#30, and makiba states it does not hold a#30 back alone.
    assert_eq!(all[0].affects, Some(1));
    assert_eq!(all[0].alone, Some(0));
    assert_eq!(all[1].affects, Some(1));
    assert_eq!(all[1].alone, Some(1));
}

#[test]
fn a_closed_blocker_is_not_counted_as_affected() {
    let text = MAIN.replacen(
        "\"issue\": 11, \"open\": true, \"alone\": true",
        "\"issue\": 11, \"open\": false, \"alone\": false",
        1,
    );
    assert_ne!(text, MAIN);
    let all = items(&text);
    // alpha#30's blocker #11 is closed: only #31 and #35 remain.
    assert_eq!(item(&all, 201).affects, Some(2));
    assert_eq!(item(&all, 201).alone, Some(1));
}

#[test]
fn an_entry_that_states_no_issue_is_not_known() {
    let all = items(MAIN);
    // 203 states no issue; the merges (205, 206) state none either: no guess from a task id.
    assert_not_known(item(&all, 203));
    assert_not_known(item(&all, 205));
    assert_not_known(item(&all, 206));
}

#[test]
fn rank_is_alone_then_affects_then_arrival() {
    let all = items(MAIN);
    // 201 and 204 both alone-start 2, 201 affects more; 208 alone-starts 1; 207 alone-starts 0
    // but affects 1; 202 affects nothing (a known 0); the entries not known rank last.
    assert_eq!(
        ids(&order::ranked(&all)),
        vec![201, 204, 208, 207, 202, 203, 205, 206]
    );
}

#[test]
fn a_deadline_in_the_output_is_ignored_and_fails_nothing() {
    let view = screen::read(MAIN).unwrap();
    let of = |id: i64| view.entries.iter().find(|p| p.id == id).unwrap();
    assert_eq!(of(204).issue.as_deref(), Some("alpha#20"));
    assert_eq!(of(204).issue_at, Some(("example/alpha".to_string(), 20)));

    let all = order::items(&view);
    for it in &all {
        let line = order::line(it);
        assert!(!line.contains("deadline"), "{line}");
    }

    // The plain recording path reads the same output without error.
    let path = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("order_main.db");
    let _ = std::fs::remove_file(&path);
    let mut conn = store::open(&path).unwrap();
    assert_eq!(
        store::import(&mut conn, MAIN, "2026-12-17T09:00:00Z".parse().unwrap()).unwrap(),
        8
    );
}

#[test]
fn without_a_not_ready_list_every_entry_is_not_known() {
    let all = items(NO_READY);
    assert_eq!(all.len(), 2);
    for it in &all {
        assert_not_known(it);
    }
}

#[test]
fn a_ready_part_of_another_type_is_not_known() {
    let text = NO_READY.replacen("\"model\": {", "\"model\": {\n  \"ready\": \"listed\",", 1);
    assert!(text.contains("\"ready\": \"listed\""));
    let all = items(&text);
    assert_eq!(all.len(), 2);
    for it in &all {
        assert_not_known(it);
    }
}

#[test]
fn a_blocked_by_not_in_the_stated_shape_makes_every_count_not_known() {
    // alpha#31's blocker has an issue number that is text and no `alone`: not the stated shape,
    // so even alpha#12, which a readable row names, gets no count.
    let all = items(ODD_REASON);
    assert_eq!(all.len(), 2);
    for it in &all {
        assert_not_known(it);
    }
}

#[test]
fn a_row_whose_blocked_by_makiba_did_not_read_makes_every_count_not_known() {
    let all = items(NO_REASON);
    assert_eq!(all.len(), 2);
    for it in &all {
        assert_not_known(it);
    }
}

#[test]
fn render_prints_both_orders_of_the_same_list() {
    let text = order::render(&screen::read(MAIN).unwrap());
    let a = text.find("== (a) arrival order").expect("section (a)");
    let b = text
        .find("== (b) by what each unblocks")
        .expect("section (b)");
    assert!(a < b);
    let order_in = |section: &str| -> Vec<i64> {
        section
            .lines()
            .filter_map(|l| {
                let at = l.find(" #")? + 2;
                l[at..].split(' ').next()?.parse().ok()
            })
            .collect()
    };
    assert_eq!(
        order_in(&text[a..b]),
        vec![203, 205, 207, 202, 201, 204, 206, 208]
    );
    assert_eq!(
        order_in(&text[b..]),
        vec![201, 204, 208, 207, 202, 203, 205, 206]
    );
}
