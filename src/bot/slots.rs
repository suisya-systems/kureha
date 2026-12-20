//! Free slots, computed by the program (kureha#91).
//!
//! The gate checks the times of a draft against the slots this module makes, so they never come
//! from a model. The input is a list of busy intervals that the caller supplies, the person's
//! working hours and the person's time zone; this module reads no calendar.
//!
//! Working hours are civil times in the person's zone, so a day with a daylight-saving change
//! holds the real number of hours between them (a window of 01:00-05:00 on the spring-forward
//! day is three hours, and 00:00-03:00 on the fall-back day is four). A time that does not exist
//! or is repeated is read as jiff's "compatible" choice. Busy intervals are absolute instants, so
//! one that crosses midnight cuts both days, overlapping or touching ones count once, and one
//! with no length is ignored.
//!
//! Nothing calls this yet outside its tests.

use jiff::{Timestamp, civil::Date, tz::TimeZone};

/// A span of time between two instants; `start` is inside it and `end` is not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Interval {
    pub start: Timestamp,
    pub end: Timestamp,
}

/// The hours of a day the person can be offered, as minutes after local midnight, on some days of
/// the week.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkingHours {
    /// Monday is index 0 and Sunday is index 6; `None` is a day with no hours.
    pub days: [Option<(u16, u16)>; 7],
}

impl WorkingHours {
    /// The same window on each day, `from_min` to `to_min` (at most 1440, the end of the day).
    pub fn every_day(from_min: u16, to_min: u16) -> Self {
        WorkingHours {
            days: [Some((from_min, to_min)); 7],
        }
    }

    /// The same window from Monday to Friday.
    pub fn weekdays(from_min: u16, to_min: u16) -> Self {
        let mut days = [None; 7];
        for d in days.iter_mut().take(5) {
            *d = Some((from_min, to_min));
        }
        WorkingHours { days }
    }
}

/// The instant `minutes` after local midnight of `date` in `tz`; 1440 is the next midnight.
fn instant(date: Date, minutes: u16, tz: &TimeZone) -> Option<Timestamp> {
    let (day, minutes) = if minutes >= 1440 {
        (date.tomorrow().ok()?, minutes - 1440)
    } else {
        (date, minutes)
    };
    let civil = day.at((minutes / 60) as i8, (minutes % 60) as i8, 0, 0);
    tz.to_timestamp(civil).ok()
}

/// The free slots in `[from, to)`, in order, each with a length: the working hours of each local
/// day, less every busy interval.
pub fn free_slots(
    busy: &[Interval],
    hours: &WorkingHours,
    tz: &TimeZone,
    from: Timestamp,
    to: Timestamp,
) -> Vec<Interval> {
    if from >= to {
        return Vec::new();
    }
    let mut busy: Vec<Interval> = busy.iter().copied().filter(|b| b.start < b.end).collect();
    busy.sort_by_key(|b| (b.start, b.end));
    let mut merged: Vec<Interval> = Vec::new();
    for b in busy {
        match merged.last_mut() {
            Some(last) if b.start <= last.end => last.end = last.end.max(b.end),
            _ => merged.push(b),
        }
    }

    let mut day = tz.to_datetime(from).date();
    let last = tz.to_datetime(to).date();
    let mut out = Vec::new();
    while day <= last {
        let index = usize::from(day.weekday().to_monday_zero_offset() as u8);
        if let Some((a, b)) = hours.days[index]
            && a < b
            && b <= 1440
            && let (Some(ws), Some(we)) = (instant(day, a, tz), instant(day, b, tz))
        {
            let mut cursor = ws.max(from);
            let end = we.min(to);
            for m in &merged {
                if m.end <= cursor {
                    continue;
                }
                if m.start >= end {
                    break;
                }
                if m.start > cursor {
                    out.push(Interval {
                        start: cursor,
                        end: m.start,
                    });
                }
                cursor = cursor.max(m.end);
            }
            if cursor < end {
                out.push(Interval { start: cursor, end });
            }
        }
        match day.tomorrow() {
            Ok(next) => day = next,
            Err(_) => break,
        }
    }
    out
}
