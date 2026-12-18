//! kureha#24: a field kureha cannot know is left out of the DM line instead of printed as
//! unknown, and a DM whose entries carry nothing to order by says so in its heading.

use kureha::bot::pending_message;
use kureha::screen;

const NOTHING_KNOWN: &str = include_str!("fixtures/screen_model_heading.json");
const SOME_KNOWN: &str = include_str!("fixtures/order_screen.json");

#[test]
fn an_entry_without_the_data_has_no_unknown_field() {
    let m = pending_message(&screen::read(NOTHING_KNOWN).unwrap(), 4);
    assert!(!m.text.contains("不明"), "{}", m.text);
    assert!(!m.text.contains("影響:"), "{}", m.text);
    assert!(!m.text.contains("単独で着手可能にする数"), "{}", m.text);
}

#[test]
fn an_entry_with_the_data_shows_the_value() {
    let m = pending_message(&screen::read(SOME_KNOWN).unwrap(), 4);
    assert!(!m.text.contains("不明"), "{}", m.text);
    assert!(m.text.contains("影響:"), "{}", m.text);
    assert!(!m.text.contains("期限"), "{}", m.text);
}

#[test]
fn a_heading_does_not_claim_an_ordering_when_nothing_orders() {
    let m = pending_message(&screen::read(NOTHING_KNOWN).unwrap(), 4);
    let head = m.text.lines().next().unwrap();
    assert!(head.contains("順位は付けず"), "{head}");
    assert!(!head.contains("多さの順"), "{head}");
}

#[test]
fn a_heading_claims_the_ordering_when_something_orders() {
    let m = pending_message(&screen::read(SOME_KNOWN).unwrap(), 4);
    let head = m.text.lines().next().unwrap();
    assert!(head.contains("多さの順"), "{head}");
}
