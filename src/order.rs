//! The ordering experiment (kureha#2): the same pending list by arrival, and ranked by what each
//! entry unblocks.
//!
//! What an entry unblocks is read from the `blocked_by` that makiba states on each row of
//! `ready.not_ready` (interface 3): the Issues that block the row, whether each is open, and
//! whether it alone holds the row back. An entry is named by its `issue` (repository and number).
//! Where either side is not stated, the counts are not known, never 0.

use crate::screen::{Blocker, Pending, View};
use std::cmp::Reverse;

/// One pending entry with what it unblocks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub pending: Pending,
    /// How many not-ready items have this entry's issue among their open blockers; `None` when
    /// not known.
    pub affects: Option<usize>,
    /// How many of those makiba states this entry's issue alone holds back; `None` when not
    /// known.
    pub alone: Option<usize>,
}

/// The entries of `view`, in the screen's order, with their counts.
pub fn items(view: &View) -> Vec<Item> {
    // Every row's blockers are read first; one that is not stated makes the whole list not known.
    // Then an item listed twice under the same ref is one piece of work, counted once.
    let held: Option<Vec<&[Blocker]>> = view.not_ready.as_ref().and_then(|list| {
        // Every row is read before any is left out, whatever its place in the list.
        let read: Option<Vec<(&Option<String>, &[Blocker])>> = list
            .iter()
            .map(|item| item.blocked_by.as_deref().map(|b| (&item.r#ref, b)))
            .collect();
        let mut seen = std::collections::BTreeSet::new();
        Some(
            read?
                .into_iter()
                .filter(|(r, _)| r.as_ref().is_none_or(|r| seen.insert(r.clone())))
                .map(|(_, b)| b)
                .collect(),
        )
    });
    view.entries
        .iter()
        .map(|p| {
            let (affects, alone) = match (&held, &p.issue_at) {
                (Some(held), Some((repo, issue))) => {
                    let naming = |b: &&Blocker| b.open && b.repo == *repo && b.issue == *issue;
                    let rows = held.iter().filter(|row| row.iter().any(|b| naming(&b)));
                    let alone = held
                        .iter()
                        .filter(|row| row.iter().any(|b| naming(&b) && b.alone))
                        .count();
                    (Some(rows.count()), Some(alone))
                }
                _ => (None, None),
            };
            Item {
                pending: p.clone(),
                affects,
                alone,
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

/// Alone makes startable, more first (not known below every count); then affects, more first;
/// then arrival order.
pub fn ranked(items: &[Item]) -> Vec<Item> {
    let mut out = arrival(items);
    // A stable sort keeps arrival order among equal keys.
    out.sort_by_key(|i| (Reverse(i.alone), Reverse(i.affects)));
    out
}

/// One entry's line. Fields are separated by three spaces.
pub fn line(item: &Item) -> String {
    let p = &item.pending;
    let count = |c: Option<usize>| c.map_or("not known".to_string(), |n| n.to_string());
    format!(
        "{} #{} {} {}   asked {}   affects: {}   alone makes startable: {}",
        p.part,
        p.id,
        p.project.as_deref().unwrap_or("-"),
        p.task_id.as_deref().unwrap_or("-"),
        p.age_s.map_or("at a time not known".to_string(), ago),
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
    section("(b) by what each unblocks", ranked(&all));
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
