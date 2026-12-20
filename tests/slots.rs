//! kureha#91: free slots are computed by the program, in the person's time zone, from supplied
//! busy intervals. No calendar is read.

use jiff::{Timestamp, tz::TimeZone};
use kureha::bot::slots::{Interval, WorkingHours, free_slots};

fn ny() -> TimeZone {
    TimeZone::get("America/New_York").unwrap()
}

fn at(tz: &TimeZone, s: &str) -> Timestamp {
    tz.to_timestamp(s.parse::<jiff::civil::DateTime>().unwrap())
        .unwrap()
}

fn iv(tz: &TimeZone, a: &str, b: &str) -> Interval {
    Interval {
        start: at(tz, a),
        end: at(tz, b),
    }
}

fn every_day(from_min: u16, to_min: u16) -> WorkingHours {
    WorkingHours::every_day(from_min, to_min)
}

/// 2026-03-08 in New York: 02:00 does not exist. Working 01:00-05:00 is three real hours, and two
/// overlapping busy intervals after the gap leave only the truly free parts.
#[test]
fn dst_overlap_yields_only_free_slots() {
    let tz = ny();
    let busy = vec![
        iv(&tz, "2026-03-08T03:30:00", "2026-03-08T04:00:00"),
        iv(&tz, "2026-03-08T03:45:00", "2026-03-08T04:30:00"),
    ];
    let slots = free_slots(
        &busy,
        &every_day(60, 300),
        &tz,
        at(&tz, "2026-03-08T00:00:00"),
        at(&tz, "2026-03-09T00:00:00"),
    );
    assert_eq!(
        slots,
        vec![
            iv(&tz, "2026-03-08T01:00:00", "2026-03-08T03:30:00"),
            iv(&tz, "2026-03-08T04:30:00", "2026-03-08T05:00:00"),
        ]
    );
    // 01:00 EST to 03:30 EDT is one and a half hours, not two and a half.
    assert_eq!(
        slots[0].end.as_second() - slots[0].start.as_second(),
        90 * 60
    );
}

/// 2026-11-01: 01:00-02:00 happens twice. Working 00:00-03:00 is four real hours.
#[test]
fn fall_back_day_has_the_repeated_hour() {
    let tz = ny();
    let slots = free_slots(
        &[],
        &every_day(0, 180),
        &tz,
        at(&tz, "2026-11-01T00:00:00"),
        at(&tz, "2026-11-02T00:00:00"),
    );
    assert_eq!(slots.len(), 1);
    assert_eq!(
        slots[0].end.as_second() - slots[0].start.as_second(),
        4 * 3600
    );
}

#[test]
fn busy_crossing_midnight_cuts_both_days() {
    let tz = ny();
    let busy = vec![iv(&tz, "2026-06-01T22:00:00", "2026-06-02T10:00:00")];
    let slots = free_slots(
        &busy,
        &every_day(9 * 60, 18 * 60),
        &tz,
        at(&tz, "2026-06-01T00:00:00"),
        at(&tz, "2026-06-03T00:00:00"),
    );
    assert_eq!(
        slots,
        vec![
            iv(&tz, "2026-06-01T09:00:00", "2026-06-01T18:00:00"),
            iv(&tz, "2026-06-02T10:00:00", "2026-06-02T18:00:00"),
        ]
    );
}

#[test]
fn the_window_clips_to_the_range_and_empty_busy_is_ignored() {
    let tz = ny();
    let busy = vec![iv(&tz, "2026-06-01T12:00:00", "2026-06-01T12:00:00")];
    let slots = free_slots(
        &busy,
        &every_day(9 * 60, 18 * 60),
        &tz,
        at(&tz, "2026-06-01T10:00:00"),
        at(&tz, "2026-06-01T11:00:00"),
    );
    assert_eq!(
        slots,
        vec![iv(&tz, "2026-06-01T10:00:00", "2026-06-01T11:00:00")]
    );
}

#[test]
fn another_zone_reads_the_hours_there() {
    let tz = TimeZone::get("Asia/Tokyo").unwrap();
    let slots = free_slots(
        &[],
        &every_day(9 * 60, 10 * 60),
        &tz,
        at(&tz, "2026-06-01T00:00:00"),
        at(&tz, "2026-06-02T00:00:00"),
    );
    assert_eq!(
        slots,
        vec![iv(&tz, "2026-06-01T09:00:00", "2026-06-01T10:00:00")]
    );
    assert_eq!(slots[0].start.to_string(), "2026-06-01T00:00:00Z");
}
