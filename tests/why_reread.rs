//! kureha#7: a stalled second read of the screen (the one that tells which entries are still
//! current) must not hold the DM back: it goes out without a "why now".

use kureha::bot::{Bot, Children, Config, Discord, InteractionRef, Log, Model, ModelError};
use kureha::bot::{Outgoing, Source};
use kureha::{Error, store};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tokio::sync::mpsc;

struct StandIn(mpsc::UnboundedSender<Outgoing>);

impl Discord for StandIn {
    async fn send(&self, _: u64, msg: Outgoing) -> Result<(), String> {
        let _ = self.0.send(msg);
        Ok(())
    }
    async fn open_dm(&self, user: u64) -> Result<u64, String> {
        Ok(1000 + user)
    }
    async fn respond(&self, _: &InteractionRef, _: Outgoing) -> Result<(), String> {
        Ok(())
    }
    async fn defer(&self, _: &InteractionRef) -> Result<(), String> {
        Ok(())
    }
    async fn followup(&self, _: &InteractionRef, _: Outgoing) -> Result<(), String> {
        Ok(())
    }
}

struct Answers;
impl Model for Answers {
    async fn ask(&self, _: &Arc<Children>, _: String) -> Result<String, ModelError> {
        Ok(r#"[{"decide":"d","why_now":"WHY","observation_ids":[1]}]"#.to_string())
    }
}

struct Quiet;
impl Log for Quiet {
    fn line(&self, _: &str) {}
}

/// The first read is at once; every later one stalls for five real seconds, longer than the DM waits.
struct Stalls(AtomicUsize);
impl Source for Stalls {
    fn read(&self) -> Result<String, Error> {
        if self.0.fetch_add(1, Ordering::SeqCst) > 0 {
            std::thread::sleep(Duration::from_secs(5));
        }
        Ok(r#"{"interface": 3, "model": {"answers": {"entries": [
            {"id": 1, "version": "v1", "task_id": "r1-11", "project": "a", "age_s": 60, "recommended_answer": "yes"}
        ]}}}"#
            .to_string())
    }
}

/// The first read has answer #1; later ones have no answer and a merge that is also #1.
struct Swaps(AtomicUsize);
impl Source for Swaps {
    fn read(&self) -> Result<String, Error> {
        let entry =
            r#"{"id": 1, "version": "v1", "task_id": "r1-11", "project": "a", "age_s": 60}"#;
        Ok(if self.0.fetch_add(1, Ordering::SeqCst) == 0 {
            format!(r#"{{"interface": 3, "model": {{"answers": {{"entries": [{entry}]}}}}}}"#)
        } else {
            format!(r#"{{"interface": 3, "model": {{"merges": [{entry}]}}}}"#)
        })
    }
}

#[tokio::test]
async fn an_id_that_now_means_an_entry_of_another_list_is_not_current() {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let config = Config {
        person: 1,
        defer_after: Duration::from_secs(3),
        stop_limit: Duration::from_secs(5),
    };
    let bot = Bot::new(config, Arc::new(StandIn(tx)), Answers, Arc::new(Quiet));
    let mut conn = store::open(std::path::Path::new(":memory:")).unwrap();
    let source = Arc::new(Swaps(AtomicUsize::new(0)));
    assert_eq!(bot.announce_pending(&source, &mut conn).await.unwrap(), 1);
    let msg = rx.recv().await.expect("the DM goes");
    assert!(msg.text.contains("r1-11"), "{}", msg.text);
    assert!(!msg.text.contains("WHY"), "{}", msg.text);
}

#[tokio::test]
async fn a_stalled_second_read_leaves_the_dm_without_a_why_and_it_still_goes() {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let config = Config {
        person: 1,
        defer_after: Duration::from_secs(3),
        stop_limit: Duration::from_secs(5),
    };
    let bot = Bot::new(config, Arc::new(StandIn(tx)), Answers, Arc::new(Quiet));
    let mut conn = store::open(std::path::Path::new(":memory:")).unwrap();
    let source = Arc::new(Stalls(AtomicUsize::new(0)));
    assert_eq!(bot.announce_pending(&source, &mut conn).await.unwrap(), 1);
    let msg = rx.recv().await.expect("the DM goes");
    assert!(msg.text.contains("r1-11"), "{}", msg.text);
    assert!(!msg.text.contains("WHY"), "{}", msg.text);
}
