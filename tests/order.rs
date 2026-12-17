//! The ordering experiment (kureha#2, slice (a) and (b)): the same pending list by arrival, and
//! ranked by deadline and dependencies, read from stand-in `makiba screen model` outputs.

use jiff::Timestamp;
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
        vec![203, 205, 202, 201, 204, 206]
    );
}

#[test]
fn affects_and_alone_makes_startable_are_counted_apart() {
    let all = items(MAIN);
    // 201 is alpha#11 (from task r5-11): it holds alpha#30, #31 and #35; #31 is held by #13 too.
    assert_eq!(item(&all, 201).affects, Some(3));
    assert_eq!(item(&all, 201).alone, Some(2));
    // 202 is alpha#12: nothing waits on it, which is known and is 0.
    assert_eq!(item(&all, 202).affects, Some(0));
    assert_eq!(item(&all, 202).alone, Some(0));
    // 204 names its issue (alpha#20) itself; its task id has no number.
    assert_eq!(item(&all, 204).affects, Some(2));
    assert_eq!(item(&all, 204).alone, Some(2));
    // 205 is alpha#13: it holds #31 only together with #11.
    assert_eq!(item(&all, 205).affects, Some(1));
    assert_eq!(item(&all, 205).alone, Some(0));
    // 206 is gamma#14, from task r7-14b (a letter suffix).
    assert_eq!(item(&all, 206).affects, Some(1));
    assert_eq!(item(&all, 206).alone, Some(1));

    let line = order::line(item(&all, 201));
    assert_eq!(field(&line, "affects: "), "3", "{line}");
    assert_eq!(field(&line, "alone makes startable: "), "2", "{line}");
    let line = order::line(item(&all, 202));
    assert_eq!(field(&line, "affects: "), "0", "{line}");
    assert_eq!(field(&line, "alone makes startable: "), "0", "{line}");
}

#[test]
fn an_entry_with_no_ref_is_not_known() {
    let all = items(MAIN);
    // 203 has no task id and no issue: what it unblocks cannot be read.
    assert_not_known(item(&all, 203));
}

#[test]
fn rank_is_deadline_then_alone_then_affects_then_arrival() {
    let all = items(MAIN);
    // 202 has the only valid deadline; 201 and 204 both alone-start 2, 201 affects more;
    // 206 alone-starts 1; 205 alone-starts 0; 203 is not known and ranks last.
    assert_eq!(
        ids(&order::ranked(&all)),
        vec![202, 201, 204, 206, 205, 203]
    );
}

#[test]
fn a_deadline_that_is_not_a_time_reads_as_none_and_fails_nothing() {
    let view = screen::read(MAIN).unwrap();
    let of = |id: i64| view.entries.iter().find(|p| p.id == id).unwrap();
    assert_eq!(
        of(202).deadline,
        Some("2026-12-18T09:00:00Z".parse::<Timestamp>().unwrap())
    );
    assert_eq!(of(204).deadline, None); // "next week"
    assert_eq!(of(205).deadline, None); // 42
    assert_eq!(of(204).issue.as_deref(), Some("alpha#20"));

    let all = order::items(&view);
    let line = order::line(item(&all, 204));
    assert_eq!(field(&line, "deadline: "), "none", "{line}");
    let line = order::line(item(&all, 202));
    assert_eq!(field(&line, "deadline: "), "2026-12-18T09:00:00Z", "{line}");

    // The plain recording path reads the same output without error.
    let path = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("order_main.db");
    let _ = std::fs::remove_file(&path);
    let mut conn = store::open(&path).unwrap();
    assert_eq!(
        store::import(&mut conn, MAIN, "2026-12-17T09:00:00Z".parse().unwrap()).unwrap(),
        6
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
    let text = NO_READY.replacen(
        "\"interface\": 2,",
        "\"interface\": 2,\n  \"ready\": \"listed\",",
        1,
    );
    assert!(text.contains("\"ready\": \"listed\""));
    let all = items(&text);
    assert_eq!(all.len(), 2);
    for it in &all {
        assert_not_known(it);
    }
}

#[test]
fn a_reason_in_an_unread_form_makes_every_count_not_known() {
    // "held by alpha#11 and alpha#13 still open" names holders kureha cannot read, so even
    // alpha#12, which a readable reason names, gets no count.
    let all = items(ODD_REASON);
    assert_eq!(all.len(), 2);
    for it in &all {
        assert_not_known(it);
    }
}

#[test]
fn a_reason_that_is_not_text_makes_every_count_not_known() {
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
        .find("== (b) by deadline and dependencies")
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
    assert_eq!(order_in(&text[a..b]), vec![203, 205, 202, 201, 204, 206]);
    assert_eq!(order_in(&text[b..]), vec![202, 201, 204, 206, 205, 203]);
}
