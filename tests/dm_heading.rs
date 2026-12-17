//! kureha#25: a pending answer entry's DM line says what is to be decided (the entry's `heading`,
//! trimmed to one line) and the recommended answer. An entry with no heading keeps today's line.

use kureha::bot::{pending_message, text};
use kureha::{order, screen};

const FIXTURE: &str = include_str!("fixtures/screen_model_heading.json");

fn line_of(id: i64) -> String {
    let message = pending_message(&screen::read(FIXTURE).unwrap(), 4);
    let needle = format!("#{id} ");
    message
        .text
        .lines()
        .find(|l| l.contains(&needle))
        .unwrap_or_else(|| panic!("no line for {id}: {}", message.text))
        .to_string()
}

#[test]
fn the_screen_reader_reads_each_answer_entrys_heading() {
    let entries = screen::parse(FIXTURE).unwrap();
    assert_eq!(
        entries[0].heading.as_deref(),
        Some("Question · Which queue should the nightly job use?")
    );
    assert_eq!(entries[2].heading, None);
}

#[test]
fn a_line_shows_the_heading_and_the_recommended_answer() {
    let line = line_of(201);
    assert!(
        line.contains("決めること: Question · Which queue should the nightly job use?"),
        "{line}"
    );
    assert!(line.contains("推奨回答: the slow queue"), "{line}");
    assert!(line.contains("依頼:"), "today's fields stay: {line}");
}

#[test]
fn a_heading_over_several_lines_is_one_trimmed_line() {
    let line = line_of(202);
    assert!(
        line.contains("決めること: Decision · Ship the change now?   推奨回答: yes"),
        "{line}"
    );
}

#[test]
fn a_long_heading_is_cut_to_stay_on_one_line() {
    let line = line_of(204);
    assert!(
        line.contains("決めること: Question · This heading is far"),
        "{line}"
    );
    assert!(line.contains("…   推奨回答: yes"), "{line}");
    assert!(!line.contains("going and going"), "{line}");
}

#[test]
fn an_entry_with_no_heading_keeps_todays_line() {
    let view = screen::read(FIXTURE).unwrap();
    let items = order::items(&view);
    let line = text::pending_line(1, &items[2]);
    assert!(!line.contains("決めること"), "{line}");
    assert!(!line.contains("推奨回答"), "{line}");
    assert!(!line.contains("不明"), "{line}");
    assert!(!line.contains("単独で着手可能にする数"), "{line}");
}
