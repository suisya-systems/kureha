//! kureha#453, what the review of its change found: a stop and a resume between the arrival of a question
//! and the start of its work let it reach the model, with the person's decisions, after the stop. A
//! question is held to the stops that were counted as it arrived, as a request to be reminded is.
//!
//! No makiba, no network, a scripted model; the decision is made up.

#[path = "common/decisions.rs"]
#[allow(dead_code)]
mod decisions;

use decisions::*;

const ASK: &str = "ごみっていつ出すんだっけ";

#[tokio::test(start_paused = true)]
async fn a_question_from_before_a_stop_does_not_reach_the_model_after_the_resume() {
    let r = rig("question-arrival");
    r.confirmed().await;
    let said = "SELECT count(*) FROM utterance";
    let (prompts, messages, rows) = (r.prompts().len(), r.messages().len(), r.rows(said));

    // The clock is first read after the stops were counted, and before the work starts.
    *r.wall.act.lock().unwrap() = Some(r.closes_and_opens());
    r.say(ASK).await;
    assert!(r.wall.act.lock().unwrap().is_none(), "no stop came between");
    assert!(r.bot.children().is_open());
    assert_eq!(r.prompts().len(), prompts, "it was handed to the model");
    // As of any work that a stop ended before it began: nothing is said of it, and nothing recorded.
    assert_eq!((r.messages().len(), r.rows(said)), (messages, rows));

    // The next one is answered.
    r.say(ASK).await;
    assert_eq!(r.prompts().len(), prompts + 1);
}

#[tokio::test(start_paused = true)]
async fn a_question_at_a_closed_gate_is_still_told_that_kureha_is_stopped() {
    let r = rig("question-closed");
    r.confirmed().await;
    let (prompts, messages) = (r.prompts().len(), r.messages().len());
    r.bot.children().set_open(false);
    r.say(ASK).await;
    assert_eq!(r.prompts().len(), prompts);
    assert_eq!(r.messages().len(), messages + 1);
}
