//! A model call's deadline ends that one child, and only that one (kureha#56).

use kureha::bot::{ChildModel, Children, Model, ModelError};
use std::sync::Arc;
use std::time::Duration;

#[tokio::test]
async fn a_passed_deadline_kills_and_reaps_that_child_and_leaves_the_gate_open() {
    let children = Arc::new(Children::new());
    let stalled = Arc::new(ChildModel::new(vec!["sleep".into(), "600".into()]));

    let (c, m) = (children.clone(), stalled.clone());
    let call = tokio::spawn(async move {
        m.ask_within(&c, String::new(), Duration::from_millis(300))
            .await
    });
    // The child is there while the deadline has not passed.
    let start = tokio::time::Instant::now();
    while children.pids().is_empty() {
        assert!(start.elapsed() < Duration::from_secs(10), "no child seen");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(call.await.unwrap(), Err(ModelError::TimedOut));

    // The runner reaps just after it answers.
    let start = tokio::time::Instant::now();
    while !children.pids().is_empty() {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "the child was not reaped"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(children.is_open(), "the gate stays open");

    // Another call still runs.
    let echo = ChildModel::new(vec!["sh".into(), "-c".into(), "echo ok".into()]);
    let answer = echo
        .ask_within(&children, String::new(), Duration::from_secs(10))
        .await;
    assert_eq!(answer, Ok("ok".to_string()));
    assert_eq!(children.spawned(), 2);
}
