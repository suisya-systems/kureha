//! kureha#22: the merge and the hand-merge entry of `makiba screen model --sample` (makiba 0.7.0,
//! interface 3, in `tests/fixtures/screen_model_real.json`) are read as `merge` and `hand_merge`
//! pending entries with the ids, work and versions the sample shows. The sample's entries carry
//! `repo` and `pr` and no `issue`, so no issue ref is read from them.

use kureha::screen;

const REAL: &str = include_str!("fixtures/screen_model_real.json");

fn of(part: &str) -> Vec<screen::Pending> {
    screen::parse(REAL)
        .unwrap()
        .into_iter()
        .filter(|p| p.part == part)
        .collect()
}

#[test]
fn the_sample_merge_is_one_merge_entry_with_its_ids() {
    let merges = of("merge");
    assert_eq!(merges.len(), 1, "{merges:?}");
    let m = &merges[0];
    assert_eq!(m.id, 25);
    assert_eq!(m.task_id.as_deref(), Some("o-6"));
    assert_eq!(m.project.as_deref(), Some("sample-d"));
    assert_eq!(m.age_s, Some(720));
    assert_eq!(m.version, "8334144af6501ebd");
    assert_eq!(m.asked_at, Some("2026-11-24T09:48:00Z".parse().unwrap()));
    assert_eq!(m.issue, None);
}

#[test]
fn the_sample_hand_merge_is_one_hand_merge_entry_with_its_ids() {
    let hand = of("hand_merge");
    assert_eq!(hand.len(), 1, "{hand:?}");
    let h = &hand[0];
    assert_eq!(h.id, 26);
    assert_eq!(h.task_id.as_deref(), Some("o-4"));
    assert_eq!(h.project.as_deref(), Some("sample-c"));
    assert_eq!(h.age_s, Some(480));
    assert_eq!(h.version, "fb342b7f83183c7d");
    assert_eq!(h.asked_at, Some("2026-11-24T09:52:00Z".parse().unwrap()));
    assert_eq!(h.issue, None);
}
