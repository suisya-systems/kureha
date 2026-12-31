//! kureha#453, what the review of its change found: a stop and a resume between the arrival of a question
//! and the start of its work let it reach the model, with the person's decisions, after the stop. A
//! question is held to the stops that were counted as it arrived, as a request to be reminded is.
//!
//! No makiba, no network, a scripted model; the decision is made up.

#[path = "common/decisions.rs"]
mod decisions;

use decisions::*;

const ASK: &str = "ごみっていつ出すんだっけ";
const NOT_ANSWERED: &str = "停止したので、答えていません。もう一度送ってください。";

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
    // The person is told, once, and nothing is recorded.
    assert_eq!(r.texts()[messages..], [NOT_ANSWERED]);
    assert_eq!(r.rows(said), rows);

    // The next one is answered, with no such word.
    r.say(ASK).await;
    assert_eq!(r.prompts().len(), prompts + 1);
    assert!(!r.texts()[messages + 1..].contains(&NOT_ANSWERED.to_string()));
}

#[tokio::test(start_paused = true)]
async fn the_word_on_a_question_not_answered_is_sent_once_also_while_kureha_is_stopped() {
    let r = rig("question-again");
    r.confirmed().await;
    let (prompts, messages) = (r.prompts().len(), r.messages().len());
    // It arrives at a closed gate, which opens before its work starts.
    let gate = r.bot.children().clone();
    gate.set_open(false);
    let opens = gate.clone();
    *r.wall.act.lock().unwrap() = Some(Box::new(move || {
        opens.set_open(true);
    }));
    r.say(ASK).await;
    assert_eq!(r.texts()[messages..], [NOT_ANSWERED]);
    // It arrives at an open gate; a stop, a resume and a stop: it is told so at once (kureha#488), and
    // no more after the resume.
    let twice = gate.clone();
    *r.wall.act.lock().unwrap() = Some(Box::new(move || {
        twice.set_open(false);
        twice.set_open(true);
        twice.set_open(false);
    }));
    r.say(ASK).await;
    settle(3).await;
    assert!(!gate.is_open());
    assert_eq!(r.texts()[messages..], [NOT_ANSWERED, NOT_ANSWERED]);
    gate.set_open(true);
    settle(3).await;
    assert!(r.wall.act.lock().unwrap().is_none());
    let texts = r.texts();
    assert_eq!(texts.len(), messages + 2, "{texts:?}");
    assert_eq!(r.prompts().len(), prompts);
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
