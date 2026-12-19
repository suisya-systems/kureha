//! kureha#69: a pruning of old daily copies that failed is tried again the same day, although
//! the day's copy is already published.

use jiff::{Timestamp, tz::TimeZone};
use kureha::backup::{KEEP_DAILY, daily};
use kureha::store;
use std::path::{Path, PathBuf};

fn dir() -> PathBuf {
    let d = std::env::temp_dir().join(format!("kureha-prune-retry-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn daily_names(d: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(d)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.contains(".daily."))
        .collect();
    v.sort();
    v
}

#[test]
fn a_prune_that_failed_is_tried_again_the_same_day() {
    let d = dir();
    let db = d.join("kureha.db");
    drop(store::open(&db).unwrap());
    let now: Timestamp = "2026-12-09T03:00:00Z".parse().unwrap();

    // The oldest copy cannot be removed (a folder stands in its place): the prune fails.
    let oldest = d.join("kureha.db.daily.2026-12-01");
    std::fs::create_dir(&oldest).unwrap();
    for day in 2..=8 {
        std::fs::write(d.join(format!("kureha.db.daily.2026-12-{day:02}")), b"x").unwrap();
    }
    assert!(daily(&db, now, &TimeZone::UTC).is_err());
    // Today's copy was published all the same.
    assert!(d.join("kureha.db.daily.2026-12-09").exists());
    assert_eq!(daily_names(&d).len(), KEEP_DAILY + 2);

    // The trouble passes; the next check the same day prunes, with nothing new to write.
    std::fs::remove_dir(&oldest).unwrap();
    std::fs::write(&oldest, b"x").unwrap();
    assert_eq!(daily(&db, now, &TimeZone::UTC).unwrap(), None);
    let names = daily_names(&d);
    assert_eq!(names.len(), KEEP_DAILY);
    assert_eq!(names[0], "kureha.db.daily.2026-12-03");
}
