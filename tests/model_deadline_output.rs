//! The deadline of a model call also bounds the collection of its output (kureha#56).

use kureha::bot::{ChildModel, Children, Model, ModelError};
use std::sync::Arc;
use std::time::Duration;

#[tokio::test]
async fn a_descendant_holding_stdout_cannot_carry_the_call_past_its_deadline() {
    let children = Arc::new(Children::new());
    // The leader exits at once; its background child keeps stdout open for 3 s.
    let model = ChildModel::new(vec!["sh".into(), "-c".into(), "sleep 3 & echo late".into()]);
    let start = tokio::time::Instant::now();
    let answer = model
        .ask_within(&children, String::new(), Duration::from_millis(300))
        .await;
    assert_eq!(answer, Err(ModelError::TimedOut));
    assert!(
        start.elapsed() < Duration::from_millis(1500),
        "answered at {:?}, long after the deadline",
        start.elapsed()
    );
    assert!(children.is_open());
}
