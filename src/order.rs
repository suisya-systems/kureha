//! The ordering experiment (kureha#2): the same pending list by arrival, and ranked by deadline and
//! by what each entry unblocks.
//!
//! What an entry unblocks is read only from the reason text of `ready.not_ready`
//! ("held by <ref> still open"). An entry's own ref is its `issue` when the screen states one,
//! else `<project>#<n>` taken from a task id of the form `r<range>-<n>` (a reading of makiba's
//! task naming, not a field makiba states). Where either side cannot be read, the counts are
//! not known, never 0.

use crate::screen::{NotReady, Pending, View};
use std::cmp::Reverse;

/// One pending entry with what it unblocks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub pending: Pending,
    /// How many not-ready items name this entry's ref among their holders; `None` when not known.
    pub affects: Option<usize>,
    /// How many of those name this entry's ref as their only holder; `None` when not known.
    pub alone: Option<usize>,
}

/// The entries of `view`, in the screen's order, with their counts.
pub fn items(view: &View) -> Vec<Item> {
    // An item listed twice under the same ref is one piece of work, counted once.
    let held: Option<Vec<Vec<String>>> = view.not_ready.as_ref().and_then(|list| {
        let mut seen = std::collections::BTreeSet::new();
        list.iter()
            .filter(|item| item.r#ref.as_ref().is_none_or(|r| seen.insert(r.clone())))
            .map(holders_of)
            .collect()
    });
    view.entries
        .iter()
        .map(|p| {
            let counts = match (&held, own_ref(p)) {
                (Some(held), Some(r)) => {
                    let naming: Vec<&Vec<String>> =
                        held.iter().filter(|h| h.contains(&r)).collect();
                    let alone = naming.iter().filter(|h| h.iter().all(|x| *x == r)).count();
                    Some((naming.len(), alone))
                }
                _ => None,
            };
            Item {
                pending: p.clone(),
                affects: counts.map(|c| c.0),
                alone: counts.map(|c| c.1),
            }
        })
        .collect()
}

/// Oldest ask first; an entry without an age last; ties by makiba's id.
pub fn arrival(items: &[Item]) -> Vec<Item> {
    let mut out = items.to_vec();
    out.sort_by_key(|i| {
        (
            i.pending.age_s.is_none(),
            Reverse(i.pending.age_s),
            i.pending.id,
        )
    });
    out
}

/// An entry with a deadline before one without, earlier deadline first; then alone makes
/// startable, then affects, more first (not known below every count); then arrival order.
pub fn ranked(items: &[Item]) -> Vec<Item> {
    let mut out = arrival(items);
    // A stable sort keeps arrival order among equal keys.
    out.sort_by_key(|i| {
        (
            i.pending.deadline.is_none(),
            i.pending.deadline,
            Reverse(i.alone),
            Reverse(i.affects),
        )
    });
    out
}

/// One entry's line. Fields are separated by three spaces.
pub fn line(item: &Item) -> String {
    let p = &item.pending;
    let count = |c: Option<usize>| c.map_or("not known".to_string(), |n| n.to_string());
    format!(
        "{} #{} {} {}   asked {}   deadline: {}   affects: {}   alone makes startable: {}",
        p.part,
        p.id,
        p.project.as_deref().unwrap_or("-"),
        p.task_id.as_deref().unwrap_or("-"),
        p.age_s.map_or("at a time not known".to_string(), ago),
        p.deadline.map_or("none".to_string(), |d| d.to_string()),
        count(item.affects),
        count(item.alone),
    )
}

/// Both orders of the same list, one section each.
pub fn render(view: &View) -> String {
    let all = items(view);
    let mut out = String::new();
    let mut section = |title: &str, list: Vec<Item>| {
        out.push_str(&format!("== {title}\n"));
        if list.is_empty() {
            out.push_str("(nothing pending)\n");
        }
        for (n, item) in list.iter().enumerate() {
            out.push_str(&format!("{}. {}\n", n + 1, line(item)));
        }
    };
    section("(a) arrival order", arrival(&all));
    section("(b) by deadline and dependencies", ranked(&all));
    out
}

fn ago(s: i64) -> String {
    match s.max(0) {
        s if s < 60 => format!("{s}s ago"),
        s if s < 3600 => format!("{}m ago", s / 60),
        s if s < 86400 => format!("{}h ago", s / 3600),
        s => format!("{}d ago", s / 86400),
    }
}

/// The entry's own ref: its stated issue, else `<project>#<n>` from a task id `r<range>-<n>`
/// with an optional letter suffix.
fn own_ref(p: &Pending) -> Option<String> {
    if let Some(issue) = &p.issue {
        return Some(issue.clone());
    }
    let task = p.task_id.as_deref()?;
    let (range, n) = task.strip_prefix('r')?.split_once('-')?;
    if range.is_empty() || !range.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let digits = n.trim_end_matches(|c: char| c.is_ascii_lowercase());
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some(format!("{}#{digits}", p.project.as_deref()?))
}

/// The holders a not-ready item's reason names; `None` when the reason cannot be read: it is not
/// text; a `held by` in it, in any case, is not the phrase `held by <ref> still open` starting a
/// word; or the item's kind is `held` and no holder is read.
fn holders_of(item: &NotReady) -> Option<Vec<String>> {
    const HELD: &str = "held by ";
    const OPEN: &str = " still open";
    let reason = item.reason.as_deref()?;
    // ASCII lowering keeps every byte index, so an index of `lower` is one of `reason`.
    let lower = reason.to_ascii_lowercase();
    let mut holders = Vec::new();
    for (at, _) in lower.match_indices("held by") {
        let starts_word = at == 0 || matches!(reason.as_bytes()[at - 1], b' ' | b';' | b',' | b'(');
        if !starts_word || !reason[at..].starts_with(HELD) {
            return None;
        }
        let after = &reason[at + HELD.len()..];
        let end = after.find(' ').unwrap_or(after.len());
        let (holder, tail) = after.split_at(end);
        if holder.is_empty() || !tail.starts_with(OPEN) {
            return None;
        }
        holders.push(holder.to_string());
    }
    if holders.is_empty() && item.kind.as_deref() == Some("held") {
        return None;
    }
    Some(holders)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reason(s: &str) -> NotReady {
        NotReady {
            r#ref: None,
            kind: None,
            reason: Some(s.to_string()),
        }
    }

    #[test]
    fn holders_are_read_from_each_held_by_phrase() {
        assert_eq!(
            holders_of(&reason("held by a#1 still open; held by a#2 still open")),
            Some(vec!["a#1".to_string(), "a#2".to_string()])
        );
        assert_eq!(holders_of(&reason("not approved")), Some(vec![]));
        assert_eq!(holders_of(&reason("held by a#1 and a#2 still open")), None);
        assert_eq!(holders_of(&reason("held by a#1")), None);
    }

    #[test]
    fn a_held_item_whose_holder_cannot_be_read_is_not_known() {
        let held = |s: &str| NotReady {
            r#ref: None,
            kind: Some("held".to_string()),
            reason: Some(s.to_string()),
        };
        assert_eq!(holders_of(&held("Held by a#1 still open")), None);
        assert_eq!(holders_of(&held("waiting on a#1")), None);
        assert_eq!(holders_of(&reason("Held by a#1 still open")), None);
        assert_eq!(
            holders_of(&held("held by a#1 still open")),
            Some(vec!["a#1".to_string()])
        );
    }

    #[test]
    fn an_item_listed_twice_is_counted_once_and_a_negative_age_is_now() {
        let view = crate::screen::read(
            r#"{"interface": 2,
                "answers": {"entries": [{"id": 1, "task_id": "r1-11", "project": "a", "age_s": -5}]},
                "ready": {"not_ready": [
                    {"ref": "a#30", "kind": "held", "reason": "held by a#11 still open"},
                    {"ref": "a#30", "kind": "held", "reason": "held by a#11 still open"}
                ]}}"#,
        )
        .unwrap();
        let all = items(&view);
        assert_eq!(all[0].affects, Some(1));
        assert_eq!(all[0].alone, Some(1));
        assert!(line(&all[0]).contains("asked 0s ago"), "{}", line(&all[0]));
    }

    #[test]
    fn held_by_inside_another_word_names_no_holder() {
        assert_eq!(holders_of(&reason("withheld by a#1 still open")), None);
    }
}
