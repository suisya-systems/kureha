//! kureha#451: an answer that a declined decision takes with it takes its handovers too, so that they
//! are never said of the next message with its id.
//!
//! The forget is the built program, so another process than the bot. No network; everything is made up.

#[path = "common/decisions.rs"]
mod decisions;

use decisions::*;

#[tokio::test(start_paused = true)]
async fn a_declined_decisions_answer_takes_its_handovers_with_it() {
    let r = rig("decline-handed");
    r.decide(RUBBISH, "決めた：それで").await;
    // An answer that was handed the decision, the last thing said, and its handover.
    r.sql(
        "INSERT INTO utterance (id, at, who, body, stopped)
         VALUES (50, '2026-12-01T00:00:00Z', 'kureha', 'made up', 0);
         INSERT INTO decision_handed (account, ref, at, decisions)
         VALUES (1, 50, '2026-12-01T00:00:00Z', '[1]');
         INSERT INTO handover (account, at, provider, model, source_table, source_id)
         VALUES (1, '2026-12-05T00:00:00Z', 'provider-old', NULL, 'utterance', 50);",
    );
    assert_eq!(r.press(&r.button(DROP)).await, None);
    assert_eq!(
        r.rows("SELECT id FROM utterance WHERE id = 50"),
        Vec::<String>::new(),
        "the answer went"
    );
    // The id is taken again, by a message dated before that handover.
    r.sql(
        "INSERT INTO utterance (id, at, who, body, stopped)
         VALUES (50, '2026-12-03T00:00:00Z', 'person', 'made up', 0);",
    );

    let (ok, text) = kureha(&r.path, &["forget", "--before", "2100-01-01T00:00:00Z"]);

    assert!(ok, "{text}");
    assert!(!text.contains("provider-old"), "{text}");
}
