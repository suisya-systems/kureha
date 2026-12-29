//! kureha#483: a wake of the notice loop begins with the wake, not where it asks the model. So a stop
//! and a resume before it has chosen its slot leave the notice to the next wake, as those right before
//! the child do (`stop_before_child.rs`). Nothing real is asked; the entry is made up.

#[path = "common/decisions.rs"]
mod decisions;

use decisions::*;
use jiff::civil::Time;
use kureha::bot::Source;
use std::sync::Arc;

/// makiba's screen with one entry.
struct Screen;

impl Source for Screen {
    fn read(&self) -> Result<String, kureha::Error> {
        Ok(r#"{"interface": 3, "model": {"answers": {"entries": [
            {"id": 7, "version": "v7", "task_id": "r1-7", "project": "a", "age_s": 60,
             "recommended_answer": "yes"}]}}}"#
            .to_string())
    }
}

/// The loop reads the clock once as it starts, and then each wake to choose its slot. It wakes at least
/// once a minute.
#[tokio::test(start_paused = true)]
async fn a_stop_and_a_resume_before_the_slot_is_chosen_leave_the_notice_to_the_next_wake() {
    let r = still("slot");
    r.bot.set_list_times(vec![Time::constant(9, 0, 0, 0)]);
    let (wall, act) = (r.wall.clone(), r.closes_and_opens());
    *r.wall.act.lock().unwrap() = Some(Box::new(move || {
        *wall.act.lock().unwrap() = Some(act);
    }));
    let (bot, db) = (r.bot.clone(), r.path.clone());
    let wakes = tokio::spawn(async move { bot.notice_loop(Arc::new(Screen), db).await });
    settle(10).await;
    assert!(r.wall.act.lock().unwrap().is_none(), "no stop came between");
    assert_eq!(r.prompts().len(), 0, "the model was asked");

    settle(60).await;
    assert_eq!(r.prompts().len(), 1, "the slot was not asked again");
    wakes.abort();
}
