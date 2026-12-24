//! Stalled entries in the morning list (kureha#89). An entry the person put off twice, or that
//! has been unanswered past a set age, is marked in the list with why. The mark is computed here
//! from the record (the entry's age on makiba's screen and the put-off promises in the store),
//! never by the model.
//!
//! The age is `KUREHA_STALLED_HOURS` (a whole number of hours; default [`DEFAULT_HOURS`]); a
//! value that does not read leaves the default. The mark's words are this module's own table,
//! in the person's language (Japanese).

use crate::screen;
use std::collections::{BTreeMap, HashMap};

/// The age, in hours, past which an unanswered entry is stalled unless the setting says
/// otherwise: three days.
pub const DEFAULT_HOURS: i64 = 72;

/// The put-offs from which an entry is stalled.
const PUT_OFFS: u32 = 2;

/// The mark's texts, in the person's language. A `{name}` is a hole.
const MARK: &str = "   ⚠ 滞留中: {reasons}";
const SEPARATOR: &str = "、";
const AGE_DAYS: &str = "{n}日以上未回答";
const AGE_HOURS: &str = "{n}時間以上未回答";
const PUT_OFF: &str = "{n}回先送り";

/// The age setting, in seconds.
fn after_seconds() -> i64 {
    let hours = std::env::var("KUREHA_STALLED_HOURS")
        .ok()
        .and_then(|v| v.trim().parse::<i64>().ok())
        .filter(|h| *h > 0)
        .unwrap_or(DEFAULT_HOURS);
    hours.saturating_mul(3600)
}

/// The mark of every stalled entry of `view`, by its makiba id. `put_offs` is how many times
/// each entry was put off.
pub(super) fn marks(view: &screen::View, put_offs: &HashMap<i64, u32>) -> BTreeMap<i64, String> {
    let after = after_seconds();
    view.entries
        .iter()
        .filter_map(|e| {
            let n = put_offs.get(&e.id).copied().unwrap_or(0);
            mark(e.age_s, n, after).map(|m| (e.id, m))
        })
        .collect()
}

/// The reasons alone of a `mark`, for the laid-out list, which has words of its own around them.
pub(super) fn reasons(mark: &str) -> &str {
    let before = MARK.split('{').next().unwrap_or_default();
    mark.strip_prefix(before).unwrap_or(mark)
}

/// The mark of an entry `age_s` old that was put off `put_offs` times, when it is stalled: its
/// age is at least `after` seconds, or it was put off at least twice. The text says which.
fn mark(age_s: Option<i64>, put_offs: u32, after: i64) -> Option<String> {
    let mut reasons = Vec::new();
    if let Some(age) = age_s.filter(|a| *a >= after) {
        // An age shown in whole days from a day on, in whole hours before.
        reasons.push(if age >= 86400 {
            AGE_DAYS.replace("{n}", &(age / 86400).to_string())
        } else {
            AGE_HOURS.replace("{n}", &(age / 3600).to_string())
        });
    }
    if put_offs >= PUT_OFFS {
        reasons.push(PUT_OFF.replace("{n}", &put_offs.to_string()));
    }
    if reasons.is_empty() {
        return None;
    }
    Some(MARK.replace("{reasons}", &reasons.join(SEPARATOR)))
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: i64 = 86400;

    #[test]
    fn a_young_entry_put_off_once_is_not_stalled() {
        assert_eq!(mark(Some(60), 1, 3 * DAY), None);
        assert_eq!(mark(None, 0, 3 * DAY), None);
    }

    #[test]
    fn an_entry_past_the_age_is_stalled_with_its_age() {
        let m = mark(Some(4 * DAY + 5), 0, 3 * DAY).unwrap();
        assert!(m.contains("4日以上未回答"), "{m}");
        assert!(!m.contains("先送り"), "{m}");
        let m = mark(Some(5 * 3600), 0, 3600).unwrap();
        assert!(m.contains("5時間以上未回答"), "{m}");
    }

    #[test]
    fn twice_put_off_is_stalled_and_both_reasons_are_said() {
        let m = mark(Some(60), 2, 3 * DAY).unwrap();
        assert!(m.contains("2回先送り") && !m.contains("未回答"), "{m}");
        let m = mark(Some(3 * DAY), 3, 3 * DAY).unwrap();
        assert!(
            m.contains("3日以上未回答") && m.contains("3回先送り"),
            "{m}"
        );
    }
}
